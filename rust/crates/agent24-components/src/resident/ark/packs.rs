//! Ark content packs (the .zim files in `library/`): list, resumable verified
//! download with progress and cancel, and remove. The reader runtime stays in
//! `super` (R-44a/b); this module is the pack half.
//!
//! Behaviour mirrors the desktop's old main-process downloader:
//! - bytes land in `.dl/<file>.part` and move to `library/<file>` only after the
//!   size and SHA-256 both match the embedded lock;
//! - a cancelled or failed download keeps the `.part` for a Range resume,
//!   except a size or hash mismatch, which deletes it;
//! - only lock-pinned URLs are ever fetched (the pack id selects the URL), so
//!   the download allow-list cannot grow beyond the lock.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use super::super::{ResidentComponent, ResidentLock};
use super::{Ark, Pack, Runtime};

/// How long a body read may stall before the download fails (the desktop used 30 s).
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackView {
    pub id: String,
    pub file: String,
    pub lang: String,
    pub default: bool,
    pub title: std::collections::BTreeMap<String, String>,
    pub summary: std::collections::BTreeMap<String, String>,
    pub bytes: u64,
    pub installed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackDownload {
    pub pack: String,
    pub received_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackFailure {
    pub pack: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PacksStatus {
    pub packs: Vec<PackView>,
    pub needs_restart: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download: Option<PackDownload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<PackFailure>,
}

#[derive(Debug, thiserror::Error)]
pub enum PackError {
    #[error("daemon is shutting down")]
    ShuttingDown,
    #[error("unknown Ark pack: {0}")]
    UnknownPack(String),
    #[error("another Ark pack download is in progress")]
    Busy,
    #[error("Ark pack download failed: {0}")]
    Network(&'static str),
    #[error("Ark pack download requires HTTPS and allows at most 5 redirects")]
    Redirect,
    #[error("Ark pack download received no data for 30 s")]
    IdleTimeout,
    #[error("Ark pack size does not match the lock")]
    SizeMismatch,
    #[error("Ark pack does not match the locked SHA-256")]
    HashMismatch,
    #[error("Ark pack storage failed: {0}")]
    Io(#[from] io::Error),
    #[error("Ark pack download cancelled")]
    Cancelled,
}

struct Active {
    pack: String,
    total: u64,
    received: Arc<AtomicU64>,
    cancel: CancellationToken,
}

#[derive(Default)]
pub(super) struct Downloads {
    active: Option<Active>,
    last_error: Option<PackFailure>,
    pub(super) needs_restart: bool,
}

impl Pack {
    fn installed(&self, base: &Path) -> bool {
        fs::metadata(base.join("library").join(&self.file))
            .is_ok_and(|m| m.is_file() && m.len() == self.bytes)
    }

    fn part(&self, base: &Path) -> PathBuf {
        base.join(".dl").join(format!("{}.part", self.file))
    }
}

impl Ark {
    pub(super) fn downloads(&self) -> MutexGuard<'_, Downloads> {
        self.downloads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(in crate::resident) fn cancel_active(&self) {
        if let Some(active) = &self.downloads().active {
            active.cancel.cancel();
        }
    }

    fn status(&self, base: &Path) -> PacksStatus {
        let state = self.downloads();
        PacksStatus {
            packs: self
                .content
                .iter()
                .map(|pack| PackView {
                    id: pack.id.clone(),
                    file: pack.file.clone(),
                    lang: pack.lang.clone(),
                    default: pack.default,
                    title: pack.title.clone(),
                    summary: pack.summary.clone(),
                    bytes: pack.bytes,
                    installed: pack.installed(base),
                })
                .collect(),
            download: state.active.as_ref().map(|a| PackDownload {
                pack: a.pack.clone(),
                received_bytes: a.received.load(Ordering::Relaxed),
                total_bytes: a.total,
            }),
            last_error: state.last_error.clone(),
            needs_restart: state.needs_restart,
        }
    }
}

impl ResidentComponent {
    pub fn ark_packs_status(&self) -> Option<PacksStatus> {
        match &self.lock {
            ResidentLock::Ark(ark) => Some(ark.status(&self.base())),
            ResidentLock::Release(_) => None,
        }
    }

    fn ark_pack(&self, id: &str) -> Result<(&Ark, &Pack), PackError> {
        if let ResidentLock::Ark(ark) = &self.lock
            && let Some(pack) = ark.content.iter().find(|p| p.id == id)
        {
            return Ok((ark, pack));
        }
        Err(PackError::UnknownPack(id.to_owned()))
    }

    pub fn ark_start_pack_download(self: &Arc<Self>, id: &str) -> Result<PacksStatus, PackError> {
        let (ark, pack) = self.ark_pack(id)?;
        let base = self.base();
        if pack.installed(&base) {
            return Ok(ark.status(&base));
        }
        let existing = fs::metadata(pack.part(&base)).map_or(0, |m| m.len());
        let received = Arc::new(AtomicU64::new(existing.min(pack.bytes)));
        let cancel = CancellationToken::new();
        {
            let mut state = ark.downloads();
            if self.closing.load(Ordering::SeqCst) {
                return Err(PackError::ShuttingDown);
            }
            if state.active.is_some() {
                return Err(PackError::Busy);
            }
            state.last_error = None;
            state.active = Some(Active {
                pack: pack.id.clone(),
                total: pack.bytes,
                received: received.clone(),
                cancel: cancel.clone(),
            });
        }
        let this = self.clone();
        let pack = pack.clone();
        let status = ark.status(&base);
        tokio::spawn(async move {
            let result = download_pack(&base, &pack, &received, &cancel).await;
            if let ResidentLock::Ark(ark) = &this.lock {
                let mut state = ark.downloads();
                state.active = None;
                match result {
                    Ok(()) => state.needs_restart = true,
                    Err(PackError::Cancelled) => {}
                    Err(error) => {
                        state.last_error = Some(PackFailure {
                            pack: pack.id,
                            message: error.to_string(),
                        });
                    }
                }
            }
        });
        Ok(status)
    }

    pub fn ark_cancel_pack_download(&self, id: &str) -> Result<PacksStatus, PackError> {
        let (ark, _) = self.ark_pack(id)?;
        if let Some(active) = &ark.downloads().active
            && active.pack == id
        {
            active.cancel.cancel();
        }
        Ok(ark.status(&self.base()))
    }

    pub fn ark_remove_pack(&self, id: &str) -> Result<PacksStatus, PackError> {
        let (ark, pack) = self.ark_pack(id)?;
        let base = self.base();
        let mut state = ark.downloads();
        if state.active.as_ref().is_some_and(|a| a.pack == id) {
            return Err(PackError::Busy);
        }
        for path in [base.join("library").join(&pack.file), pack.part(&base)] {
            match fs::remove_file(path) {
                Ok(()) => state.needs_restart = true,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        if state.last_error.as_ref().is_some_and(|e| e.pack == id) {
            state.last_error = None;
        }
        drop(state);
        Ok(ark.status(&base))
    }
}

/// Fetch (or resume) `pack` into `.dl/<file>.part`, verify size and SHA-256
/// against the lock, then rename into `library/`. Cancellation and network
/// failures keep the `.part`; a size or hash mismatch deletes it.
async fn download_pack(
    base: &Path,
    pack: &Pack,
    received: &AtomicU64,
    cancel: &CancellationToken,
) -> Result<(), PackError> {
    let dest = base.join("library").join(&pack.file);
    if cancel.is_cancelled() {
        return Err(PackError::Cancelled);
    }
    let dl = base.join(".dl");
    fs::create_dir_all(&dl)?;
    let part = pack.part(base);
    let existing = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    received.store(existing.min(pack.bytes), Ordering::SeqCst);
    if existing < pack.bytes
        && let Err(error) = fetch_to_part(pack, &part, existing, received, cancel).await
    {
        if matches!(error, PackError::SizeMismatch) {
            fs::remove_file(&part)?;
        }
        return Err(error);
    }
    let size = fs::metadata(&part)?.len();
    if size != pack.bytes {
        let _ = fs::remove_file(&part);
        return Err(PackError::SizeMismatch);
    }
    let digest = {
        let part = part.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || sha256_file(&part, &cancel))
            .await
            .map_err(|e| io::Error::other(e.to_string()))??
    };
    if !crate::download::hash_matches(&digest, &pack.sha256) {
        let _ = fs::remove_file(&part);
        return Err(PackError::HashMismatch);
    }
    if cancel.is_cancelled() {
        return Err(PackError::Cancelled);
    }
    fs::create_dir_all(base.join("library"))?;
    fs::rename(&part, &dest)?;
    Ok(())
}

async fn fetch_to_part(
    pack: &Pack,
    part: &Path,
    start: u64,
    received: &AtomicU64,
    cancel: &CancellationToken,
) -> Result<(), PackError> {
    let builder = Runtime::client().connect_timeout(Duration::from_secs(15));
    #[cfg(test)]
    let builder = if pack.url.starts_with("http://127.0.0.1:") {
        builder.no_proxy().https_only(false)
    } else {
        builder
    };
    let client = builder
        .build()
        .map_err(|_| PackError::Network("client initialization"))?;
    let mut request = client.get(&pack.url);
    if start > 0 {
        request = request.header(reqwest::header::RANGE, format!("bytes={start}-"));
    }
    let mut response = tokio::select! {
        _ = cancel.cancelled() => return Err(PackError::Cancelled),
        result = tokio::time::timeout(IDLE_TIMEOUT, request.send()) => {
            result.map_err(|_| PackError::IdleTimeout)?
                .map_err(|_| PackError::Network("request failed"))?
        }
    };
    // The redirect policy stops anything that is not HTTPS; a stopped
    // redirect comes back as the 3xx response itself.
    if response.status().is_redirection() {
        return Err(PackError::Redirect);
    }
    let status = response.status();
    if !status.is_success() {
        return Err(PackError::Network("unsuccessful HTTP status"));
    }
    // 206 appends to the existing .part; anything else starts over.
    let append = start > 0 && status == reqwest::StatusCode::PARTIAL_CONTENT;
    let mut received_bytes = if append { start } else { 0 };
    received.store(received_bytes, Ordering::SeqCst);
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create(true);
    if append {
        options.append(true);
    } else {
        options.truncate(true);
    }
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(part).await?;
    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(PackError::Cancelled),
            chunk = tokio::time::timeout(IDLE_TIMEOUT, response.chunk()) => {
                match chunk {
                    Ok(Ok(Some(chunk))) => chunk,
                    Ok(Ok(None)) => break,
                    Ok(Err(_)) => return Err(PackError::Network("body interrupted")),
                    Err(_) => return Err(PackError::IdleTimeout),
                }
            }
        };
        if received_bytes + chunk.len() as u64 > pack.bytes {
            return Err(PackError::SizeMismatch);
        }
        file.write_all(&chunk).await?;
        received_bytes += chunk.len() as u64;
        received.store(received_bytes, Ordering::SeqCst);
    }
    file.flush().await?;
    Ok(())
}

fn sha256_file(path: &Path, cancel: &CancellationToken) -> Result<String, PackError> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(PackError::Cancelled);
        }
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

#[cfg(test)]
mod tests;
