//! ME4-S3 §4.4 — manifest facts a module-side caller needs before it has a
//! connection, and the digest both sides compute the same way.
//!
//! `manifest_digest` moved here from `agent24-os-packages/src/discovery.rs`
//! (ME4-S3 §4.4, M4): the kernel's install-time discovery and a module's
//! handshake now compute the manifest digest with the same function.
//! `os-packages` keeps its old path working by re-exporting this one.
//!
//! `ManifestFacts`/`facts_from_yaml` are new: a **lenient** read of the three
//! fields a module needs out of its own `domain-os.yml` to build its
//! `initialize` request (name, route namespace, requested capabilities) —
//! deliberately NOT `agent24_domain::DomainOsManifest`, which is strict
//! (`deny_unknown_fields`, requires `impl_kind`/`spawn`/etc.) and validates
//! fields no module-side caller needs to enforce a second time; the kernel
//! already validated the manifest before it spawned the module (§4.4).

use serde::Deserialize;

/// Self-check failures never contain manifest values or parser diagnostics.
#[derive(Debug)]
pub enum ManifestCheckError {
    InvalidYaml { origin: &'static str },
    InvalidMapping { origin: &'static str },
    UnsupportedValue,
    Mismatch { keys: String },
    Read(std::io::Error),
    NotRegular,
    TooLarge,
}

impl std::fmt::Display for ManifestCheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidYaml { origin } => write!(f, "{origin} manifest is invalid YAML"),
            Self::InvalidMapping { origin } => write!(
                f,
                "{origin} manifest must be a mapping with string top-level keys"
            ),
            Self::UnsupportedValue => write!(
                f,
                "manifest requires string keys, finite numbers and untagged YAML values"
            ),
            Self::Mismatch { keys } => write!(
                f,
                "manifest differs from compiled baseline at top-level keys: {keys}"
            ),
            Self::Read(error) => write!(f, "reading published manifest: {error}"),
            Self::NotRegular => write!(f, "published manifest must be a regular file"),
            Self::TooLarge => write!(f, "published manifest exceeds YAML size limit"),
        }
    }
}

impl std::error::Error for ManifestCheckError {}

impl From<std::io::Error> for ManifestCheckError {
    fn from(error: std::io::Error) -> Self {
        Self::Read(error)
    }
}

fn parse_baseline(
    yaml: &[u8],
    origin: &'static str,
) -> Result<serde_yaml::Mapping, ManifestCheckError> {
    let value: serde_yaml::Value =
        serde_yaml::from_slice(yaml).map_err(|_| ManifestCheckError::InvalidYaml { origin })?;
    match value {
        serde_yaml::Value::Mapping(mapping) if mapping.keys().all(|key| key.as_str().is_some()) => {
            Ok(mapping)
        }
        _ => Err(ManifestCheckError::InvalidMapping { origin }),
    }
}

/// Hash compact JSON with recursively sorted keys, preserving sequence order.
/// First-party identity excludes only the top-level installation metadata.
///
/// # Errors
/// Invalid YAML, non-string keys, tagged values or non-finite numbers.
pub fn manifest_semantic_digest(bytes: &[u8]) -> Result<String, ManifestCheckError> {
    use ManifestCheckError::UnsupportedValue;
    use serde_yaml::Value;

    fn canonical(value: Value) -> Result<serde_json::Value, ManifestCheckError> {
        match value {
            Value::Mapping(map) => {
                let mut sorted = std::collections::BTreeMap::new();
                for (key, value) in map {
                    let Value::String(key) = key else {
                        return Err(UnsupportedValue);
                    };
                    sorted.insert(key, canonical(value)?);
                }
                Ok(serde_json::Value::Object(sorted.into_iter().collect()))
            }
            Value::Sequence(items) => items
                .into_iter()
                .map(canonical)
                .collect::<Result<_, _>>()
                .map(serde_json::Value::Array),
            Value::Tagged(_) => Err(UnsupportedValue),
            Value::Number(n) if !n.as_f64().is_some_and(f64::is_finite) => Err(UnsupportedValue),
            scalar => serde_json::to_value(scalar).map_err(|_| UnsupportedValue),
        }
    }

    let mut map = parse_baseline(bytes, "input")?;
    map.remove("integrity");
    let value = canonical(Value::Mapping(map))?;
    Ok(manifest_digest(
        &serde_json::to_vec(&value).map_err(|_| UnsupportedValue)?,
    ))
}

/// Select exact handshake bytes, comparing published semantics against the compiled baseline.
/// Only the published document's top-level `integrity` is excluded.
/// Both YAML values and kernel-parsed business fields must match.
///
/// # Errors
/// Invalid YAML/mappings or changed semantics; diagnostics never echo untrusted text.
pub fn select_manifest<'a>(
    embedded: &'a [u8],
    published: Option<&'a [u8]>,
) -> Result<&'a [u8], ManifestCheckError> {
    let Some(published) = published else {
        return Ok(embedded);
    };
    let baseline = parse_baseline(embedded, "embedded")?;
    let mut disk = parse_baseline(published, "on-disk")?;
    disk.remove(serde_yaml::Value::String("integrity".into()));
    if baseline != disk {
        let mut keys: Vec<_> = baseline
            .keys()
            .filter(|key| baseline.get(*key) != disk.get(*key))
            .filter_map(serde_yaml::Value::as_str)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if disk.keys().any(|key| !baseline.contains_key(key)) {
            keys.push("<unknown keys>");
        }
        return Err(ManifestCheckError::Mismatch {
            keys: keys.join(", "),
        });
    }
    let parse = |bytes, origin| {
        std::str::from_utf8(bytes)
            .ok()
            .and_then(|yaml| agent24_domain::DomainOsManifest::from_yaml(yaml).ok())
            .ok_or(ManifestCheckError::InvalidYaml { origin })
    };
    // Parse original text with the kernel parser; Value equality alone is insufficient.
    let baseline = parse(embedded, "embedded")?;
    let disk = parse(published, "on-disk")?;
    if !baseline.eq_ignoring_integrity(&disk) {
        return Err(ManifestCheckError::Mismatch {
            keys: "<typed mismatch>".into(),
        });
    }
    Ok(published)
}

/// Read a published manifest without following symlinks, with a bounded allocation.
/// The explicit path lets development/tests avoid changing the process cwd.
///
/// # Errors
/// Every read failure except NotFound, non-regular files, and oversized files.
pub fn read_published_manifest(
    path: &std::path::Path,
) -> Result<Option<Vec<u8>>, ManifestCheckError> {
    use rustix::fs::{Mode, OFlags, open};
    use std::io::Read;
    let fd = match open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(ManifestCheckError::Read(error.into())),
    };
    let file = std::fs::File::from(fd);
    if !file.metadata()?.is_file() {
        return Err(ManifestCheckError::NotRegular);
    }
    let limit = agent24_domain::DomainOsManifest::MAX_YAML_BYTES;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(ManifestCheckError::TooLarge);
    }
    Ok(Some(bytes))
}

/// The three fields a module reads out of its own manifest text to build its
/// `initialize` request. Anything else in the YAML is ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestFacts {
    pub name: String,
    pub route_namespace: String,
    pub kernel_capabilities: Vec<String>,
}

/// Lenient wire shape: no `deny_unknown_fields` (L4) — this is a read, not a
/// validation; the kernel already validated the manifest at mount time.
#[derive(Deserialize)]
struct RawFacts {
    name: String,
    route_namespace: String,
    #[serde(default)]
    kernel_capabilities: Vec<String>,
}

/// Parse the three facts out of a `domain-os.yml` document.
///
/// # Errors
/// The document is not valid YAML, or is missing `name`/`route_namespace`.
pub fn facts_from_yaml(yaml: &str) -> Result<ManifestFacts, String> {
    let raw: RawFacts = serde_yaml::from_str(yaml).map_err(|e| e.to_string())?;
    Ok(ManifestFacts {
        name: raw.name,
        route_namespace: raw.route_namespace,
        kernel_capabilities: raw.kernel_capabilities,
    })
}

/// `sha256:` and the lowercase hex of `bytes`: the manifest digest format
/// (SPEC §3). Moved from `agent24-os-packages/src/discovery.rs` (ME4-S3 §4.4,
/// M4) so the kernel's discovery and a module's handshake share one
/// function.
#[must_use]
pub fn manifest_digest(bytes: &[u8]) -> String {
    use sha2::Digest;
    let hash = sha2::Sha256::digest(bytes);
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256:");
    for b in hash {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn semantic_digest_ignores_yaml_layout_and_only_top_level_integrity() {
        let source = b"# source\nname: 'demo'\nspawn:\n  command: bin/demo\n  args: [a, b]\n";
        let mut installed: serde_yaml::Value = serde_yaml::from_slice(source).unwrap();
        installed["integrity"]["sha256"] = "first".into();
        let published = serde_yaml::to_string(&installed).unwrap();
        let shuffled = b"spawn: {args: [a, b], command: bin/demo}\nname: demo";
        let digest = manifest_semantic_digest(source).unwrap();
        assert_eq!(
            digest,
            manifest_semantic_digest(published.as_bytes()).unwrap()
        );
        assert_eq!(digest, manifest_semantic_digest(shuffled).unwrap());
        assert_eq!(
            digest,
            manifest_semantic_digest(published.replace("first", "second").as_bytes()).unwrap()
        );
        assert_eq!(
            digest,
            manifest_digest(br#"{"name":"demo","spawn":{"args":["a","b"],"command":"bin/demo"}}"#)
        );
        for changed in [
            "name: other\nspawn: {args: [a, b], command: bin/demo}",
            "name: demo\nspawn: {args: [b, a], command: bin/demo}",
            "name: demo\nspawn: {args: [a, b], command: bin/other}",
            "name: demo\nspawn: {args: [a, b], command: bin/demo, integrity: x}",
        ] {
            assert_ne!(
                digest,
                manifest_semantic_digest(changed.as_bytes()).unwrap()
            );
        }
    }

    #[test]
    fn semantic_digest_rejects_unsupported_yaml() {
        for yaml in [
            "1: x",
            "a: [{1: x}]",
            "a: !custom value",
            "a: .nan",
            "a: .inf",
        ] {
            assert!(manifest_semantic_digest(yaml.as_bytes()).is_err(), "{yaml}");
        }
    }

    #[test]
    fn digest_is_sha256_hex_with_prefix() {
        assert_eq!(
            manifest_digest(b"abc"),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn facts_from_yaml_reads_three_fields_and_ignores_the_rest() {
        let yaml = "name: sin90\nroute_namespace: /api/v1/sin90\nkernel_capabilities: [events, memory]\nimpl_kind: subprocess\nspawn:\n  command: bin/sin90\n";
        let facts = facts_from_yaml(yaml).unwrap();
        assert_eq!(facts.name, "sin90");
        assert_eq!(facts.route_namespace, "/api/v1/sin90");
        assert_eq!(facts.kernel_capabilities, vec!["events", "memory"]);
    }

    #[test]
    fn facts_from_yaml_defaults_missing_kernel_capabilities_to_empty() {
        let yaml = "name: minimal\nroute_namespace: /api/v1/minimal\n";
        let facts = facts_from_yaml(yaml).unwrap();
        assert!(facts.kernel_capabilities.is_empty());
    }

    #[test]
    fn facts_from_yaml_rejects_missing_required_field() {
        let yaml = "name: minimal\n";
        assert!(facts_from_yaml(yaml).is_err());
    }
}

#[cfg(test)]
mod selfcheck_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    const BASE: &[u8] = b"name: module\nversion: 0.1.0\nroute_namespace: /api/v1/module\nevent_module: module\ndata_dir: ~/.agent24/os/module/\nimpl_kind: out_of_process_provider\nspawn: {command: bin/module}\n";

    #[test]
    fn absent_and_reformatted_preserve_bytes() {
        assert_eq!(select_manifest(BASE, None).unwrap(), BASE);
        let disk = format!(
            "# published\n{}integrity: {{manifest: files.json, sha256: digest, files: [], executables: []}}\n",
            std::str::from_utf8(BASE).unwrap().replace(
                "spawn: {command: bin/module}",
                "spawn:\n  command: bin/module"
            )
        );
        assert_eq!(
            select_manifest(BASE, Some(disk.as_bytes())).unwrap(),
            disk.as_bytes()
        );
    }

    #[test]
    fn scalar_spellings_follow_both_value_and_kernel_semantics() {
        use agent24_domain::DomainOsManifest;
        for (left, right) in [
            ("1", "0x1"),
            ("null", "~"),
            ("true", "yes"),
            ("true", "True"),
            ("1", "\"1\""),
        ] {
            let yaml = |arg: &str| {
                format!(
                    "name: module\nversion: 0.1.0\nroute_namespace: /api/v1/module\nevent_module: module\ndata_dir: ~/.agent24/os/module/\nimpl_kind: out_of_process_provider\nspawn: {{command: bin/module, args: [{arg}]}}\n"
                )
            };
            let embedded = yaml(left);
            let disk = yaml(right);
            let a = DomainOsManifest::from_yaml(&embedded);
            let b = DomainOsManifest::from_yaml(&disk);
            let values_equal = parse_baseline(embedded.as_bytes(), "embedded").unwrap()
                == parse_baseline(disk.as_bytes(), "on-disk").unwrap();
            let result = select_manifest(embedded.as_bytes(), Some(disk.as_bytes()));
            let kernel_equal = matches!((&a, &b), (Ok(a), Ok(b)) if a == b);
            assert_eq!(
                result.is_ok(),
                values_equal && kernel_equal,
                "{left} vs {right}"
            );
        }
    }

    #[test]
    fn kernel_rejects_invalid_published_integrity_without_echoing_values() {
        let disk = format!(
            "{}integrity: {{secret: secret}}\n",
            std::str::from_utf8(BASE).unwrap()
        );
        let error = select_manifest(BASE, Some(disk.as_bytes())).unwrap_err();
        assert!(matches!(
            error,
            ManifestCheckError::InvalidYaml { origin: "on-disk" }
        ));
        assert!(!format!("{error:?}").contains("secret"));
    }

    #[test]
    fn changes_report_only_known_keys() {
        const BASE: &[u8] = b"name: module\nspawn: {command: bin/module}\n";
        for (disk, keys) in [
            ("name: secret\nspawn: {command: bin/module}\n", "name"),
            ("name: module\n", "spawn"),
            (
                "name: secret\nsecret-key: secret-value\n",
                "name, spawn, <unknown keys>",
            ),
            (
                "name: module\nspawn: {command: bin/module}\nsecret-key: secret-value\n",
                "<unknown keys>",
            ),
        ] {
            let error = select_manifest(BASE, Some(disk.as_bytes())).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("manifest differs from compiled baseline at top-level keys: {keys}")
            );
            assert!(!format!("{error:?}").contains("secret"));
        }
    }

    #[test]
    fn invalid_yaml_duplicate_keys_and_documents_are_rejected() {
        for disk in [
            "name: [secret",
            "name: a\nname: b",
            "spawn: {command: a, command: b}",
            "name: a\n---\nname: b",
            "---\n---",
        ] {
            for (embedded, published, origin) in [
                (BASE, disk.as_bytes(), "on-disk"),
                (disk.as_bytes(), BASE, "embedded"),
            ] {
                let error = select_manifest(embedded, Some(published)).unwrap_err();
                assert!(
                    matches!(error, ManifestCheckError::InvalidYaml { origin: actual } if actual == origin),
                    "{error:?}"
                );
            }
        }
    }

    #[test]
    fn non_mapping_and_non_string_keys_are_rejected() {
        for disk in ["", "[]", "42", "1: secret"] {
            for (embedded, published) in [(BASE, disk.as_bytes()), (disk.as_bytes(), BASE)] {
                assert!(matches!(
                    select_manifest(embedded, Some(published)),
                    Err(ManifestCheckError::InvalidMapping { .. })
                ));
            }
        }
    }

    #[test]
    fn file_missing_falls_back_but_other_open_errors_do_not() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            read_published_manifest(&dir.path().join("absent"))
                .unwrap()
                .is_none()
        );
        let path = dir.path().join("file");
        std::fs::write(&path, BASE).unwrap();
        assert_eq!(read_published_manifest(&path).unwrap().unwrap(), BASE);
        assert!(matches!(
            read_published_manifest(&path.join("child")),
            Err(ManifestCheckError::Read(_))
        ));
    }

    #[test]
    fn file_links_and_non_regular_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, BASE).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(read_published_manifest(&link).is_err());
        std::fs::remove_file(&file).unwrap();
        assert!(read_published_manifest(&link).is_err());
        assert!(matches!(
            read_published_manifest(dir.path()),
            Err(ManifestCheckError::NotRegular)
        ));
        let fifo = dir.path().join("fifo");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        assert!(matches!(
            read_published_manifest(&fifo),
            Err(ManifestCheckError::NotRegular)
        ));
    }

    #[test]
    fn file_size_boundary_is_enforced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        let limit = agent24_domain::DomainOsManifest::MAX_YAML_BYTES;
        std::fs::write(&path, vec![b'#'; limit]).unwrap();
        assert_eq!(
            read_published_manifest(&path).unwrap().unwrap().len(),
            limit
        );
        std::fs::write(&path, vec![b'#'; limit + 1]).unwrap();
        assert!(matches!(
            read_published_manifest(&path),
            Err(ManifestCheckError::TooLarge)
        ));
    }
}
