//! Downloadable content of a resident component: the data files a component
//! declares in a [`ContentCatalog`]. List, resumable verified download with
//! progress and cancel, and remove. Nothing here starts or stops the component.
//!
//! Layout under `<root>/<id>/`: finished files in `<catalog dir>/<file>`,
//! downloads in progress in `.dl/<file>.part`.
//! - bytes move out of `.dl/` only after the size and SHA-256 both match the
//!   catalog;
//! - a cancelled or failed download keeps the `.part` for a Range resume,
//!   except a size or hash mismatch, which deletes it;
//! - only catalog URLs are ever fetched (the item id selects the URL), so the
//!   download allow-list cannot grow beyond the catalog;
//! - installed means the file exists with the catalog's size; the hash is not
//!   recomputed.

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

use super::{ResidentComponent, ResidentRegistry};
use crate::lock::{ComponentLock, Localized};

/// How long a body read may stall before the download fails.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// One downloadable data file.
#[derive(Debug, Clone)]
pub struct ContentItem {
    /// Lowercase letters, digits and hyphens.
    pub id: String,
    /// A single path segment.
    pub file: String,
    pub lang: Option<String>,
    pub default: bool,
    pub name: Localized,
    pub summary: Localized,
    pub bytes: u64,
    pub url: String,
    pub sha256: String,
}

/// What a component may download: `items`, stored in `<root>/<id>/<dir>/`.
#[derive(Debug, Clone)]
pub struct ContentCatalog {
    /// A single path segment.
    pub dir: String,
    pub items: Vec<ContentItem>,
}

fn single_segment(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}

fn item_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl ContentCatalog {
    /// What the lock declares in `content` and `content_dir`; `None` for no content.
    pub(super) fn from_lock(lock: &ComponentLock) -> Option<Self> {
        let catalog = Self {
            dir: lock.content_dir().to_owned(),
            items: lock
                .content
                .iter()
                .map(|item| ContentItem {
                    id: item.id.clone(),
                    file: item.file.clone(),
                    lang: item.lang.clone(),
                    default: item.default,
                    name: item.name.clone(),
                    summary: item.summary.clone(),
                    bytes: item.bytes,
                    url: item.url.clone(),
                    sha256: item.sha256.clone(),
                })
                .collect(),
        };
        (!catalog.items.is_empty() && catalog.validate().is_ok()).then_some(catalog)
    }

    fn validate(&self) -> Result<(), String> {
        if !single_segment(&self.dir) || self.dir == ".dl" {
            return Err(format!("content dir is not a single name: {}", self.dir));
        }
        for (index, item) in self.items.iter().enumerate() {
            if !item_id(&item.id) {
                return Err(format!("invalid content id: {}", item.id));
            }
            if !single_segment(&item.file) {
                return Err(format!("content file is not a single name: {}", item.file));
            }
            if self.items[..index]
                .iter()
                .any(|other| other.id == item.id || other.file == item.file)
            {
                return Err(format!("duplicate content item: {}", item.id));
            }
        }
        Ok(())
    }

    fn item(&self, id: &str) -> Option<&ContentItem> {
        self.items.iter().find(|item| item.id == id)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ContentItemView {
    pub id: String,
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    pub default: bool,
    pub name: Localized,
    pub summary: Localized,
    pub bytes: u64,
    pub installed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContentDownload {
    pub item: String,
    pub received_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContentFailure {
    pub item: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContentStatus {
    pub items: Vec<ContentItemView>,
    pub needs_restart: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download: Option<ContentDownload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<ContentFailure>,
}

#[derive(Debug, thiserror::Error)]
pub enum ContentError {
    #[error("daemon is shutting down")]
    ShuttingDown,
    #[error("the component declares no content")]
    NotDeclared,
    #[error("unknown content item: {0}")]
    UnknownItem(String),
    #[error("another content download is in progress")]
    Busy,
    #[error("content download failed: {0}")]
    Network(&'static str),
    #[error("content download requires HTTPS and allows at most 5 redirects")]
    Redirect,
    #[error("content download received no data for 30 s")]
    IdleTimeout,
    #[error("content size does not match the lock")]
    SizeMismatch,
    #[error("content does not match the locked SHA-256")]
    HashMismatch,
    #[error("content storage failed: {0}")]
    Io(#[from] io::Error),
    #[error("content download cancelled")]
    Cancelled,
}

struct Active {
    item: String,
    total: u64,
    received: Arc<AtomicU64>,
    cancel: CancellationToken,
}

/// One component's download state: at most one transfer at a time.
#[derive(Default)]
pub(super) struct Downloads {
    active: Option<Active>,
    last_error: Option<ContentFailure>,
    pub(super) needs_restart: bool,
}

impl ContentItem {
    fn installed(&self, base: &Path, dir: &str) -> bool {
        fs::metadata(base.join(dir).join(&self.file))
            .is_ok_and(|m| m.is_file() && m.len() == self.bytes)
    }

    fn part(&self, base: &Path) -> PathBuf {
        base.join(".dl").join(format!("{}.part", self.file))
    }
}

/// HTTPS only, at most 5 redirects, every hop HTTPS.
pub(super) fn https_client() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            // The starting URL counts as the first previous URL.
            if attempt.previous().len() > 5 {
                return attempt.stop();
            }
            #[cfg(test)]
            if attempt.previous().first().is_some_and(|start| {
                start.host_str() == Some("127.0.0.1") && start.origin() == attempt.url().origin()
            }) {
                return attempt.follow();
            }
            if attempt.url().scheme() == "https" {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
}

impl ResidentRegistry {
    /// Replace the content catalog of the registered component `id`. A catalog
    /// normally comes from the lock; fixtures need this because a lock only takes
    /// https content addresses. It must be called while the registry is being built.
    #[cfg(any(test, feature = "test-support"))]
    pub fn declare_content(&mut self, id: &str, catalog: ContentCatalog) -> Result<(), String> {
        catalog.validate()?;
        let component = self
            .components
            .get_mut(id)
            .and_then(Arc::get_mut)
            .ok_or_else(|| format!("no component to declare content for: {id}"))?;
        component.content = Some(catalog);
        Ok(())
    }
}

impl ResidentComponent {
    pub(super) fn downloads(&self) -> MutexGuard<'_, Downloads> {
        self.downloads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn content_download_active(&self) -> bool {
        self.downloads().active.is_some()
    }

    pub(super) fn cancel_active_content(&self) {
        if let Some(active) = &self.downloads().active {
            active.cancel.cancel();
        }
    }

    /// Every content file that is installed now, in the catalog's order.
    pub(super) fn installed_content_files(&self) -> Vec<PathBuf> {
        let base = self.base();
        self.content
            .iter()
            .flat_map(|catalog| {
                let dir = base.join(&catalog.dir);
                let base = &base;
                catalog
                    .items
                    .iter()
                    .filter(move |item| item.installed(base, &catalog.dir))
                    .map(move |item| dir.join(&item.file))
            })
            .collect()
    }

    fn catalog(&self) -> Result<&ContentCatalog, ContentError> {
        self.content.as_ref().ok_or(ContentError::NotDeclared)
    }

    fn catalog_item(&self, id: &str) -> Result<(&ContentCatalog, &ContentItem), ContentError> {
        let catalog = self.catalog()?;
        let item = catalog
            .item(id)
            .ok_or_else(|| ContentError::UnknownItem(id.to_owned()))?;
        Ok((catalog, item))
    }

    fn status_of(&self, catalog: &ContentCatalog) -> ContentStatus {
        let base = self.base();
        let state = self.downloads();
        ContentStatus {
            items: catalog
                .items
                .iter()
                .map(|item| ContentItemView {
                    id: item.id.clone(),
                    file: item.file.clone(),
                    lang: item.lang.clone(),
                    default: item.default,
                    name: item.name.clone(),
                    summary: item.summary.clone(),
                    bytes: item.bytes,
                    installed: item.installed(&base, &catalog.dir),
                })
                .collect(),
            download: state.active.as_ref().map(|a| ContentDownload {
                item: a.item.clone(),
                received_bytes: a.received.load(Ordering::Relaxed),
                total_bytes: a.total,
            }),
            last_error: state.last_error.clone(),
            needs_restart: state.needs_restart,
        }
    }

    /// `None` when the component declares no content.
    pub fn content_status(&self) -> Option<ContentStatus> {
        self.content.as_ref().map(|catalog| self.status_of(catalog))
    }

    pub fn start_content_download(
        self: &Arc<Self>,
        id: &str,
    ) -> Result<ContentStatus, ContentError> {
        let (catalog, item) = self.catalog_item(id)?;
        let base = self.base();
        if item.installed(&base, &catalog.dir) {
            return Ok(self.status_of(catalog));
        }
        let existing = fs::metadata(item.part(&base)).map_or(0, |m| m.len());
        let received = Arc::new(AtomicU64::new(existing.min(item.bytes)));
        let cancel = CancellationToken::new();
        {
            let mut state = self.downloads();
            if self.closing.load(Ordering::SeqCst) {
                return Err(ContentError::ShuttingDown);
            }
            if state.active.is_some() {
                return Err(ContentError::Busy);
            }
            state.last_error = None;
            state.active = Some(Active {
                item: item.id.clone(),
                total: item.bytes,
                received: received.clone(),
                cancel: cancel.clone(),
            });
        }
        let this = self.clone();
        let (dir, item) = (catalog.dir.clone(), item.clone());
        let status = self.status_of(catalog);
        tokio::spawn(async move {
            let result = download_item(&base, &dir, &item, &received, &cancel).await;
            // The component was in use until the download ended.
            this.touch_usage();
            let mut state = this.downloads();
            state.active = None;
            match result {
                Ok(()) => state.needs_restart = true,
                Err(ContentError::Cancelled) => {}
                Err(error) => {
                    state.last_error = Some(ContentFailure {
                        item: item.id,
                        message: error.to_string(),
                    });
                }
            }
        });
        Ok(status)
    }

    pub fn cancel_content_download(&self, id: &str) -> Result<ContentStatus, ContentError> {
        let (catalog, _) = self.catalog_item(id)?;
        if let Some(active) = &self.downloads().active
            && active.item == id
        {
            active.cancel.cancel();
        }
        Ok(self.status_of(catalog))
    }

    pub fn remove_content(&self, id: &str) -> Result<ContentStatus, ContentError> {
        let (catalog, item) = self.catalog_item(id)?;
        let base = self.base();
        let mut state = self.downloads();
        if state.active.as_ref().is_some_and(|a| a.item == id) {
            return Err(ContentError::Busy);
        }
        for path in [base.join(&catalog.dir).join(&item.file), item.part(&base)] {
            match fs::remove_file(path) {
                Ok(()) => state.needs_restart = true,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        if state.last_error.as_ref().is_some_and(|e| e.item == id) {
            state.last_error = None;
        }
        drop(state);
        Ok(self.status_of(catalog))
    }
}

/// Fetch (or resume) `item` into `.dl/<file>.part`, verify size and SHA-256
/// against the catalog, then rename into `<dir>/`. Cancellation and network
/// failures keep the `.part`; a size or hash mismatch deletes it.
async fn download_item(
    base: &Path,
    dir: &str,
    item: &ContentItem,
    received: &AtomicU64,
    cancel: &CancellationToken,
) -> Result<(), ContentError> {
    let dest = base.join(dir).join(&item.file);
    if cancel.is_cancelled() {
        return Err(ContentError::Cancelled);
    }
    let dl = base.join(".dl");
    fs::create_dir_all(&dl)?;
    let part = item.part(base);
    let existing = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    received.store(existing.min(item.bytes), Ordering::SeqCst);
    if existing < item.bytes
        && let Err(error) = fetch_to_part(item, &part, existing, received, cancel).await
    {
        if matches!(error, ContentError::SizeMismatch) {
            fs::remove_file(&part)?;
        }
        return Err(error);
    }
    let size = fs::metadata(&part)?.len();
    if size != item.bytes {
        let _ = fs::remove_file(&part);
        return Err(ContentError::SizeMismatch);
    }
    let digest = {
        let part = part.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || sha256_file(&part, &cancel))
            .await
            .map_err(|e| io::Error::other(e.to_string()))??
    };
    if !crate::download::hash_matches(&digest, &item.sha256) {
        let _ = fs::remove_file(&part);
        return Err(ContentError::HashMismatch);
    }
    if cancel.is_cancelled() {
        return Err(ContentError::Cancelled);
    }
    fs::create_dir_all(base.join(dir))?;
    fs::rename(&part, &dest)?;
    Ok(())
}

async fn fetch_to_part(
    item: &ContentItem,
    part: &Path,
    start: u64,
    received: &AtomicU64,
    cancel: &CancellationToken,
) -> Result<(), ContentError> {
    let builder = https_client().connect_timeout(Duration::from_secs(15));
    #[cfg(test)]
    let builder = if item.url.starts_with("http://127.0.0.1:") {
        builder.no_proxy().https_only(false)
    } else {
        builder
    };
    let client = builder
        .build()
        .map_err(|_| ContentError::Network("client initialization"))?;
    let mut request = client.get(&item.url);
    if start > 0 {
        request = request.header(reqwest::header::RANGE, format!("bytes={start}-"));
    }
    let mut response = tokio::select! {
        _ = cancel.cancelled() => return Err(ContentError::Cancelled),
        result = tokio::time::timeout(IDLE_TIMEOUT, request.send()) => {
            result.map_err(|_| ContentError::IdleTimeout)?
                .map_err(|_| ContentError::Network("request failed"))?
        }
    };
    // The redirect policy stops anything that is not HTTPS; a stopped
    // redirect comes back as the 3xx response itself.
    if response.status().is_redirection() {
        return Err(ContentError::Redirect);
    }
    let status = response.status();
    if !status.is_success() {
        return Err(ContentError::Network("unsuccessful HTTP status"));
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
            _ = cancel.cancelled() => return Err(ContentError::Cancelled),
            chunk = tokio::time::timeout(IDLE_TIMEOUT, response.chunk()) => {
                match chunk {
                    Ok(Ok(Some(chunk))) => chunk,
                    Ok(Ok(None)) => break,
                    Ok(Err(_)) => return Err(ContentError::Network("body interrupted")),
                    Err(_) => return Err(ContentError::IdleTimeout),
                }
            }
        };
        if received_bytes + chunk.len() as u64 > item.bytes {
            return Err(ContentError::SizeMismatch);
        }
        file.write_all(&chunk).await?;
        received_bytes += chunk.len() as u64;
        received.store(received_bytes, Ordering::SeqCst);
    }
    file.flush().await?;
    Ok(())
}

fn sha256_file(path: &Path, cancel: &CancellationToken) -> Result<String, ContentError> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(ContentError::Cancelled);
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
