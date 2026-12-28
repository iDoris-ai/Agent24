//! Kiwix publishes tarballs outside the signed GitHub release format. Only the
//! embedded lock supplies starting URLs. Kiwix can redirect to regional HTTPS mirrors.

use super::{
    DownloadError, InstallError, ResidentError, Run,
    content::{ContentCatalog, ContentItem, https_client},
};
use crate::integrity::{clean_path, set_unix_mode, sha256_hex};
use crate::lock::Localized;
use flate2::read::GzDecoder;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lock {
    id: String,
    version: String,
    run: Run,
    assets: BTreeMap<String, Runtime>,
    #[serde(default)]
    content: Vec<Pack>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Runtime {
    url: String,
    bytes: u64,
    sha256: String,
    serve_binary: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pack {
    id: String,
    url: String,
    sha256: String,
    lang: String,
    default: bool,
    title: Localized,
    summary: Localized,
    file: String,
    bytes: u64,
}

pub(super) struct Ark {
    pub id: String,
    pub version: String,
    pub run: Run,
    asset: Runtime,
    content: Vec<Pack>,
}

impl Ark {
    pub fn embedded(platform: &str) -> Result<Option<Self>, serde_json::Error> {
        let mut lock: Lock = serde_json::from_str(include_str!("../../ark.lock.json"))?;
        Ok(lock.assets.remove(platform).map(|asset| Self {
            id: lock.id,
            version: lock.version,
            run: lock.run,
            asset,
            content: lock.content,
        }))
    }

    /// The private lock's packs as the kernel's generic content catalog.
    pub fn catalog(&self) -> ContentCatalog {
        ContentCatalog {
            dir: "library".into(),
            items: self
                .content
                .iter()
                .map(|pack| ContentItem {
                    id: pack.id.clone(),
                    file: pack.file.clone(),
                    lang: Some(pack.lang.clone()),
                    default: pack.default,
                    name: pack.title.clone(),
                    summary: pack.summary.clone(),
                    bytes: pack.bytes,
                    url: pack.url.clone(),
                    sha256: pack.sha256.clone(),
                })
                .collect(),
        }
    }

    /// What the private lock declares, in the generic terms the kernel reads: the
    /// content catalog, and the reader as the component's interface.
    pub fn declared(&self) -> (ContentCatalog, Option<crate::lock::Ui>) {
        let ui = crate::lock::Ui {
            path: self.run.ready_http_path.clone(),
        };
        (self.catalog(), Some(ui))
    }

    pub fn installed(&self, base: &Path) -> bool {
        let runtime = base.join("runtime");
        fs::read(runtime.join(".installed.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .is_some_and(|marker| marker["sha256"] == self.asset.sha256)
            && runtime.join(&self.asset.serve_binary).is_file()
    }

    pub async fn install(&self, base: PathBuf) -> Result<(), ResidentError> {
        if self.installed(&base) {
            return Ok(());
        }
        let bytes = self.asset.download().await?;
        let asset = self.asset.clone();
        tokio::task::spawn_blocking(move || asset.unpack(&base, &bytes))
            .await
            .map_err(|e| InstallError::ChildFailed(e.to_string()))??;
        Ok(())
    }

    pub fn launch(&self, base: &Path) -> Result<(PathBuf, Vec<PathBuf>), InstallError> {
        if !self.installed(base) {
            return Err(InstallError::ManifestViolation(
                "Ark runtime missing or stale".into(),
            ));
        }
        let library = base.join("library");
        let mut args: Vec<_> = self
            .content
            .iter()
            .filter_map(|pack| {
                let path = library.join(&pack.file);
                path.metadata()
                    .is_ok_and(|m| m.is_file() && m.len() == pack.bytes)
                    .then_some(path)
            })
            .collect();
        if args.is_empty() {
            // Kiwix needs a positional input even before the first optional ZIM.
            fs::write(
                base.join("data/empty.xml"),
                r#"<feed xmlns="http://www.w3.org/2005/Atom"/>"#,
            )?;
            args.extend([PathBuf::from("--library"), PathBuf::from("empty.xml")]);
        }
        Ok((base.join("runtime").join(&self.asset.serve_binary), args))
    }
}

impl Runtime {
    async fn download(&self) -> Result<Vec<u8>, DownloadError> {
        let builder = https_client();
        #[cfg(test)]
        let builder = if self.url.starts_with("http://127.0.0.1:") {
            builder.no_proxy().https_only(false)
        } else {
            builder
        };
        let mut response = builder
            .read_timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| DownloadError::Network("client initialization"))?
            .get(&self.url)
            .send()
            .await
            .map_err(|_| DownloadError::Network("request failed"))?;
        if response.status().is_redirection() {
            return Err(DownloadError::Redirect(
                "expected HTTPS within 5 redirects".into(),
            ));
        }
        if !response.status().is_success() {
            return Err(DownloadError::Network("unsuccessful HTTP status"));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| DownloadError::Network("body interrupted"))?
        {
            if (bytes.len() + chunk.len()) as u64 > self.bytes {
                return Err(DownloadError::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.len() as u64 != self.bytes {
            return Err(DownloadError::Network("wrong size"));
        }
        if sha256_hex(&bytes) != self.sha256 {
            return Err(DownloadError::HashMismatch);
        }
        Ok(bytes)
    }

    fn unpack(&self, base: &Path, bytes: &[u8]) -> Result<(), InstallError> {
        fs::create_dir_all(base)?;
        let staging = tempfile::tempdir_in(base)?;
        let mut archive = tar::Archive::new(GzDecoder::new(bytes));
        for entry in archive.entries()? {
            let mut entry = entry?;
            let kind = entry.header().entry_type();
            clean_path(&entry.path()?.to_string_lossy(), kind.is_dir())
                .map_err(InstallError::ManifestViolation)?;
            if !kind.is_dir() && !kind.is_file() {
                return Err(InstallError::ManifestViolation(
                    "unexpected Ark entry type".into(),
                ));
            }
            entry.unpack_in(staging.path())?;
        }
        let binary = staging.path().join(&self.serve_binary);
        if !binary.is_file() {
            return Err(InstallError::ManifestViolation(
                "missing kiwix-serve".into(),
            ));
        }
        set_unix_mode(&binary, 0o755)?;
        fs::write(
            staging.path().join(".installed.json"),
            serde_json::json!({"sha256":self.sha256}).to_string(),
        )?;
        let runtime = base.join("runtime");
        if runtime.exists() {
            fs::remove_dir_all(&runtime)?;
        }
        fs::rename(staging.path(), runtime)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
