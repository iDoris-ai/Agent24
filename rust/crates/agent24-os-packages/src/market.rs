//! Signed market entries, pinned outside the package and rechecked on discovery.
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use agent24_domain::{DomainOsManifest, operation::OperationAccess};
use agent24_os_proto::{manifest::manifest_semantic_digest, sandbox::SandboxGrants};
use serde::Deserialize;

pub const FILE_NAME: &str = "os-market-entries.json";
const PUBLIC_KEYS: &str = include_str!("../../../../locks/market-public-keys.json");
const FIRST_PARTY: &str = include_str!("../../../../locks/first-party-packages.json");

#[derive(Debug, Clone, Default)]
pub struct Policy {
    pub record: Option<PathBuf>,
    #[cfg(any(test, feature = "test-support"))]
    test_keys: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    version: String,
    manifest_digest: String,
    artifact_digest: String,
    signing_identifier: String,
    permissions: BTreeMap<String, Access>,
    sandbox: SandboxGrants,
    sequence: u64,
    commit: String,
    provenance_digest: String,
    signature: String,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Access {
    Read,
    Write,
    Confirm,
}

/// Only the verifier can construct this snapshot.
#[derive(Debug, Clone)]
pub struct VerifiedEntry {
    entry: Entry,
    raw: String,
}

impl VerifiedEntry {
    pub fn permissions(&self) -> BTreeMap<String, OperationAccess> {
        self.entry
            .permissions
            .iter()
            .map(|(name, access)| {
                (
                    name.clone(),
                    match access {
                        Access::Read => OperationAccess::Read,
                        Access::Write => OperationAccess::Write,
                        Access::Confirm => OperationAccess::Confirm,
                    },
                )
            })
            .collect()
    }

    pub fn sandbox(&self) -> &SandboxGrants {
        &self.entry.sandbox
    }

    pub fn verify_package(
        &self,
        dir: &Path,
        signature: &crate::signature::Policy,
    ) -> Result<(), String> {
        let bytes =
            fs::read(dir.join(crate::discovery::MANIFEST_FILE)).map_err(|e| e.to_string())?;
        let manifest =
            DomainOsManifest::from_yaml(std::str::from_utf8(&bytes).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        if manifest.name() != self.entry.name
            || manifest.version() != self.entry.version
            || manifest_semantic_digest(&bytes).map_err(|e| e.to_string())?
                != self.entry.manifest_digest
        {
            return Err("market entry manifest mismatch".into());
        }
        let spawn = manifest
            .spawn()
            .ok_or("market package requires a program")?;
        let program = agent24_os_proto::launch::resolve(spawn, dir).map_err(|e| e.to_string())?;
        let bytes = fs::read(&program).map_err(|e| e.to_string())?;
        if crate::discovery::manifest_digest(&bytes) != self.entry.artifact_digest {
            return Err("market entry artifact mismatch".into());
        }
        if cfg!(target_os = "macos") {
            signature
                .verifier
                .verify_identity(
                    &program,
                    agent24_os_proc::DEVELOPER_ID_TEAM_ID,
                    &self.entry.signing_identifier,
                )
                .map_err(|_| "market package signing identity mismatch")?;
        }
        Ok(())
    }
}

impl Policy {
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_test_keys(mut self, keys: Vec<String>) -> Self {
        self.test_keys = Some(keys);
        self
    }

    pub fn verify(&self, raw: &str) -> Result<VerifiedEntry, String> {
        let mut value: serde_json::Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        let entry: Entry = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
        value
            .as_object_mut()
            .ok_or("market entry must be an object")?
            .remove("signature");
        value.sort_all_objects();
        let message = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
        let signature = decode_hex::<64>(&entry.signature)?;
        let keys: Vec<String> = serde_json::from_str(PUBLIC_KEYS).map_err(|e| e.to_string())?;
        #[cfg(any(test, feature = "test-support"))]
        let keys = self.test_keys.clone().unwrap_or(keys);
        let mut verified = false;
        for key in keys {
            let key = decode_hex::<32>(&key)?;
            verified |= ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
                .verify(&message, &signature)
                .is_ok();
        }
        if !verified {
            return Err("market entry signature rejected".into());
        }
        let reserved: Vec<serde_json::Value> =
            serde_json::from_str(FIRST_PARTY).map_err(|e| e.to_string())?;
        if !agent24_domain::is_valid_module_name(&entry.name)
            || entry.signing_identifier != format!("market.{}", entry.name)
            || reserved
                .iter()
                .any(|row| row["signing_identifier"].as_str() == Some(&entry.signing_identifier))
        {
            return Err("market entry signing identifier is reserved or invalid".into());
        }
        for digest in [
            &entry.manifest_digest,
            &entry.artifact_digest,
            &entry.provenance_digest,
        ] {
            if !digest
                .strip_prefix("sha256:")
                .is_some_and(agent24_components::integrity::is_sha256_hex)
            {
                return Err("invalid market entry digest".into());
            }
        }
        if entry.sequence == 0 || entry.commit.trim().is_empty() {
            return Err("market entry requires a positive sequence and commit".into());
        }
        Ok(VerifiedEntry {
            entry,
            raw: raw.to_owned(),
        })
    }

    pub fn prepare(
        &self,
        raw: &str,
        dir: &Path,
        signature: &crate::signature::Policy,
    ) -> Result<VerifiedEntry, String> {
        if self.record.is_none() {
            return Err("market install requires a state directory".into());
        }
        let entry = self.verify(raw)?;
        entry.verify_package(dir, signature)?;
        self.check_sequence(&entry, &self.read()?)?;
        Ok(entry)
    }

    pub fn pinned(
        &self,
        name: &str,
        dir: &Path,
        signature: &crate::signature::Policy,
    ) -> Result<Option<VerifiedEntry>, String> {
        let entries = self.read()?;
        let Some(raw) = entries.get(name) else {
            return Ok(None);
        };
        let entry = self.verify(raw)?;
        if entry.entry.name != name {
            return Err("market entry name mismatch".into());
        }
        entry.verify_package(dir, signature)?;
        Ok(Some(entry))
    }

    fn read(&self) -> Result<BTreeMap<String, String>, String> {
        let Some(path) = &self.record else {
            return Ok(BTreeMap::new());
        };
        match crate::trusted_teams::read_trust_file(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(format!("cannot read market entries: {e}")),
        }
    }

    fn check_sequence(
        &self,
        entry: &VerifiedEntry,
        entries: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        if let Some(raw) = entries.get(&entry.entry.name) {
            let previous = self.verify(raw)?;
            if entry.entry.sequence < previous.entry.sequence {
                return Err("market entry sequence rollback".into());
            }
            if entry.entry.sequence == previous.entry.sequence
                && entry.entry.signature != previous.entry.signature
            {
                return Err("market entry sequence already pins different contents".into());
            }
        }
        Ok(())
    }

    /// Retain the signed entry across uninstall so the highest accepted sequence survives.
    pub(crate) fn pin(&self, entry: &VerifiedEntry) -> Result<(), String> {
        let path = self
            .record
            .as_ref()
            .ok_or("market install requires a state directory")?;
        let mut entries = self.read()?;
        self.check_sequence(entry, &entries)?;
        entries.insert(entry.entry.name.clone(), entry.raw.clone());
        let dir = path.parent().ok_or("missing market state directory")?;
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("tmp");
        let result = (|| -> Result<(), String> {
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(|e| e.to_string())?;
            file.write_all(&serde_json::to_vec(&entries).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            fs::rename(&tmp, path).map_err(|e| e.to_string())
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

fn decode_hex<const N: usize>(text: &str) -> Result<[u8; N], String> {
    if text.len() != N * 2 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid market key or signature encoding".into());
    }
    let mut bytes = [0; N];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte =
            u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).map_err(|e| e.to_string())?;
    }
    Ok(bytes)
}
