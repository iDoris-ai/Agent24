//! Download pinned archives without making them executable.

use crate::{
    install::{OperationLock, operation_lock},
    lock::{ComponentLock, VerifiedLock},
    storage::{open_regular, prepare_cache},
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    future::Future,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio_util::sync::CancellationToken;
use url::Url;

// Compressed cap for a locked component archive (resident services, J-9 in
// COMPONENT-SPEC-v1 甲.7). Bounds disk consumption even when Content-Length is
// absent or false. Domain packages (form 1) never come through here.
pub const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
// GitHub release asset hosts: https://docs.github.com/en/rest/releases/assets
// and the iDoris v0.4.0 asset's observed 302 on 2026-10-28:
// github.com/iDoris-ai/iDoris/releases/download/v0.4.0/
// idoris-v0.4.0-aarch64-apple-darwin.tar.gz -> release-assets.githubusercontent.com.
// objects.githubusercontent.com is GitHub's other release object host.
pub const RELEASE_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
/// Slowest sustained rate a locked download is given time for: 256 KiB/s, about
/// 2 Mbit/s. See [`total_timeout_for`].
pub const MIN_DOWNLOAD_RATE: u64 = 256 * 1024;
/// A download that receives nothing for this long fails, whatever its total time
/// allows. Same value as the content downloads' idle timeout.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// The total time a download of `bytes` gets: `bytes / MIN_DOWNLOAD_RATE`, never less
/// than `floor` (the caller's [`DownloadOptions::total_timeout`], 300 s by default)
/// and never more than [`MAX_ARCHIVE_BYTES`] needs at that rate (2048 s). Without a
/// size the floor stands.
#[must_use]
pub fn total_timeout_for(bytes: Option<u64>, floor: Duration) -> Duration {
    let bytes = bytes.unwrap_or(0).min(MAX_ARCHIVE_BYTES);
    floor.max(Duration::from_millis(bytes * 1000 / MIN_DOWNLOAD_RATE))
}

/// Redirect hops allowed when an embedded lock names a source outside GitHub.
const EXTERNAL_REDIRECTS: usize = 5;
const RELEASE_REDIRECTS: usize = 10;

#[derive(Debug, Clone)]
pub struct DownloadOptions {
    pub connect_timeout: Duration,
    /// The least total time a download gets. A pinned asset with a size gets
    /// more when it needs it ([`total_timeout_for`]).
    pub total_timeout: Duration,
    /// May lower the limit, but cannot exceed MAX_ARCHIVE_BYTES.
    pub max_bytes: u64,
    pub progress: Option<tokio::sync::watch::Sender<DownloadProgress>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DownloadProgress {
    pub bytes_done: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<u64>,
}

struct ProgressReporter<'a> {
    sender: Option<&'a tokio::sync::watch::Sender<DownloadProgress>>,
    last: Option<tokio::time::Instant>,
}
impl ProgressReporter<'_> {
    fn report(&mut self, progress: DownloadProgress) {
        if let Some(sender) = self.sender
            && self
                .last
                .is_none_or(|last| last.elapsed() >= Duration::from_millis(250))
        {
            sender.send_replace(progress);
            self.last = Some(tokio::time::Instant::now());
        }
    }
    async fn finish(&mut self, progress: DownloadProgress) {
        if let Some(sender) = self.sender
            && *sender.borrow() != progress
        {
            if let Some(last) = self.last {
                tokio::time::sleep_until(last + Duration::from_millis(250)).await;
            }
            self.report(progress);
        }
    }
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(15),
            total_timeout: Duration::from_secs(300),
            max_bytes: MAX_ARCHIVE_BYTES,
            progress: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct VerifiedArchive {
    pub path: PathBuf,
    pub sha256: String,
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("component download failed: {0}")]
    Network(&'static str),
    #[error("component download destination rejected: {0}")]
    Redirect(String),
    #[error("component archive exceeds the size limit")]
    TooLarge,
    #[error("component archive does not match the locked SHA-256")]
    HashMismatch,
    #[error("component download cancelled")]
    Cancelled,
    #[error("component cache I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("component is unavailable for this platform")]
    UnsupportedPlatform,
    #[error("component installation is already in progress")]
    Busy,
    /// A bundled archive whose length is not the lock's `bytes` (J-18).
    #[error("bundled archive has {found} bytes, the lock pins {pinned}")]
    BundledSize { found: u64, pinned: u64 },
}

/// One pinned release file: where it lives, its file name and the digest it must have.
#[derive(Debug, Clone)]
pub struct PinnedAsset {
    pub url: String,
    pub name: String,
    pub sha256: String,
    /// Set only by [`PinnedAsset::from_verified`]: the source is outside GitHub and
    /// this is the exact size the embedded lock records for it.
    pub(crate) external_bytes: Option<u64>,
    /// The size the lock records for the asset, wherever it lives. Only sets the
    /// total time limit ([`total_timeout_for`]).
    pub(crate) bytes: Option<u64>,
}

impl PinnedAsset {
    /// A GitHub release file. This is the only kind code outside this crate can build.
    pub fn release(url: String, name: String, sha256: String) -> Self {
        Self {
            url,
            name,
            sha256,
            external_bytes: None,
            bytes: None,
        }
    }

    pub fn from_lock(lock: &ComponentLock, platform: &str) -> Result<Self, DownloadError> {
        let asset = lock
            .asset_for(platform)
            .ok_or(DownloadError::UnsupportedPlatform)?;
        Ok(Self {
            url: lock.asset_url(asset),
            name: asset.name.clone(),
            sha256: asset.sha256.clone(),
            external_bytes: None,
            bytes: asset.bytes,
        })
    }

    /// As [`PinnedAsset::from_lock`], and an asset `url` outside GitHub is accepted:
    /// any https host, exact size, sha256. A GitHub address keeps the release rules.
    pub fn from_verified(lock: &VerifiedLock, platform: &str) -> Result<Self, DownloadError> {
        let mut pinned = Self::from_lock(lock, platform)?;
        let asset = lock
            .asset_for(platform)
            .ok_or(DownloadError::UnsupportedPlatform)?;
        let on_github = Url::parse(&pinned.url).is_ok_and(|url| validate_url(&url).is_ok());
        if asset.url.is_some() && !on_github {
            // `validate` makes `bytes` mandatory next to `url`; a lock mutated after
            // parsing gets a size nothing can match rather than no limit.
            pinned.external_bytes = Some(asset.bytes.unwrap_or(0));
        }
        Ok(pinned)
    }
}

/// [`download_locked_asset`] for an embedded lock, whose asset may live outside GitHub.
pub async fn download_verified_asset(
    lock: &VerifiedLock,
    platform: &str,
    cache_dir: &Path,
    opts: &DownloadOptions,
    cancel: &CancellationToken,
) -> Result<VerifiedArchive, DownloadError> {
    let asset = PinnedAsset::from_verified(lock, platform)?;
    let policy = FetchPolicy {
        external: asset.external_bytes.is_some(),
        #[cfg(any(test, feature = "test-support"))]
        http_origin: None,
    };
    let policy = &policy;
    download_with(&asset, cache_dir, opts, cancel, |url| async move {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(local) = test_http_source(&url) {
            let policy = FetchPolicy {
                external: true,
                http_origin: Some(local.clone()),
            };
            let client = fetch_client(opts, &policy)?;
            return fetch_response(&client, local, &policy).await;
        }
        let client = fetch_client(opts, policy)?;
        fetch_response(&client, url, policy).await
    })
    .await
}

/// File name of a locked asset in a bundled-archive directory (COMPONENT-SPEC-v1 甲.5,
/// J-18): `<sha256>-<name>`, both from the lock. The packaging step writes this name and
/// the kernel looks only for it.
#[must_use]
pub fn bundled_archive_name(asset: &crate::lock::Asset) -> String {
    format!("{}-{}", asset.sha256, asset.name)
}

/// Where the bundled archive for `lock` on `platform` would be in `dir`, whether or not
/// it is there.
#[must_use]
pub fn bundled_archive_path(lock: &ComponentLock, platform: &str, dir: &Path) -> Option<PathBuf> {
    lock.asset_for(platform)
        .map(|asset| dir.join(bundled_archive_name(asset)))
}

/// Take the locked asset from a bundled-archive directory instead of the network: the
/// file named by [`bundled_archive_name`] goes through the same cache, size cap, exact
/// size and SHA-256 checks as a download, and ends up as the same verified cache file.
/// When the lock records `bytes`, any other length is refused before a byte is read
/// ([`DownloadError::BundledSize`]), for a GitHub release asset as for any other. The
/// file may belong to another user ([`crate::storage::open_bundled`]).
/// `Ok(None)`: there is no such file (or the verified cache already serves it, then
/// `Some`). A file that is there and does not pass is the downloader's error
/// ([`DownloadError::HashMismatch`], [`DownloadError::TooLarge`], ...); nothing of it is
/// kept. No network request is made.
pub async fn copy_bundled_asset(
    lock: &VerifiedLock,
    platform: &str,
    bundled_dir: &Path,
    cache_dir: &Path,
    opts: &DownloadOptions,
    cancel: &CancellationToken,
) -> Result<Option<VerifiedArchive>, DownloadError> {
    let asset = PinnedAsset::from_verified(lock, platform)?;
    let Some(path) = bundled_archive_path(lock, platform, bundled_dir) else {
        return Err(DownloadError::UnsupportedPlatform);
    };
    let file = match blocking(move || match crate::storage::open_bundled(&path) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    })
    .await?
    {
        Some(file) => file,
        None => return Ok(None),
    };
    let length = file.metadata()?.len();
    let pinned = lock.asset_for(platform).and_then(|asset| asset.bytes);
    let source = LocalFile {
        file: tokio::fs::File::from_std(file),
        length,
    };
    download_with(&asset, cache_dir, opts, cancel, |_url| async move {
        // Asked only when the verified cache does not serve it. The lock's size, whatever
        // the asset's address: a bundled file of another length is not the pinned one and
        // is not read at all.
        match pinned {
            Some(pinned) if pinned != length => Err(DownloadError::BundledSize {
                found: length,
                pinned,
            }),
            _ => Ok(source),
        }
    })
    .await
    .map(Some)
}

/// The locked asset from the verified cache only (J-18: a start the kernel makes by
/// itself never downloads). Not cached, or the cache no longer matches the lock: an error,
/// and no request is made.
pub async fn cached_verified_asset(
    lock: &VerifiedLock,
    platform: &str,
    cache_dir: &Path,
    cancel: &CancellationToken,
) -> Result<VerifiedArchive, DownloadError> {
    let asset = PinnedAsset::from_verified(lock, platform)?;
    download_with(
        &asset,
        cache_dir,
        &DownloadOptions::default(),
        cancel,
        |_url| async { Err::<LocalFile, _>(DownloadError::Network("not in the verified cache")) },
    )
    .await
}

/// A bundled archive read in place of a response body.
struct LocalFile {
    file: tokio::fs::File,
    length: u64,
}

impl Source for LocalFile {
    fn content_length(&self) -> Option<u64> {
        Some(self.length)
    }
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, DownloadError> {
        use tokio::io::AsyncReadExt;
        let mut buffer = vec![0u8; 64 * 1024];
        let count = self.file.read(&mut buffer).await?;
        if count == 0 {
            return Ok(None);
        }
        buffer.truncate(count);
        Ok(Some(buffer))
    }
}

/// Tests only (never in a release build): a locked asset address answered by a
/// plain-HTTP server on loopback.
#[cfg(any(test, feature = "test-support"))]
pub static TEST_HTTP_SOURCES: std::sync::Mutex<std::collections::BTreeMap<String, Url>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

#[cfg(any(test, feature = "test-support"))]
fn test_http_source(url: &Url) -> Option<Url> {
    TEST_HTTP_SOURCES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(url.as_str())
        .cloned()
}

/// Fetch or reverify an archive while holding the component's operation lock.
pub async fn download_locked_asset(
    lock: &ComponentLock,
    platform: &str,
    cache_dir: &Path,
    opts: &DownloadOptions,
    cancel: &CancellationToken,
) -> Result<VerifiedArchive, DownloadError> {
    download_pinned(
        &PinnedAsset::from_lock(lock, platform)?,
        cache_dir,
        opts,
        cancel,
    )
    .await
}

/// The generic downloader: GitHub host allow-list, size cap, SHA-256, cancel,
/// progress and one operation lock per component.
pub async fn download_pinned(
    asset: &PinnedAsset,
    cache_dir: &Path,
    opts: &DownloadOptions,
    cancel: &CancellationToken,
) -> Result<VerifiedArchive, DownloadError> {
    download_with(asset, cache_dir, opts, cancel, |url| async move {
        let policy = FetchPolicy::default();
        let client = fetch_client(opts, &policy)?;
        fetch_response(&client, url, &policy).await
    })
    .await
}

#[derive(Default)]
struct FetchPolicy {
    /// Any https host and at most [`EXTERNAL_REDIRECTS`] hops, instead of the GitHub
    /// allow-list. Only [`download_verified_asset`] sets it.
    external: bool,
    // The HTTP exception exists only in unit tests and is restricted to their
    // exact local origin. Redirects to any other HTTP origin remain forbidden.
    #[cfg(any(test, feature = "test-support"))]
    http_origin: Option<Url>,
}
impl FetchPolicy {
    fn validate(&self, url: &Url) -> Result<(), DownloadError> {
        #[cfg(any(test, feature = "test-support"))]
        if self
            .http_origin
            .as_ref()
            .is_some_and(|origin| origin.origin() == url.origin())
            && url.username().is_empty()
            && url.password().is_none()
        {
            return Ok(());
        }
        if self.external {
            validate_external_url(url)
        } else {
            validate_url(url)
        }
    }
    fn redirects(&self) -> usize {
        if self.external {
            EXTERNAL_REDIRECTS
        } else {
            RELEASE_REDIRECTS
        }
    }
}
fn fetch_client(
    opts: &DownloadOptions,
    policy: &FetchPolicy,
) -> Result<reqwest::Client, DownloadError> {
    let https_only = true;
    #[cfg(any(test, feature = "test-support"))]
    let https_only = https_only && policy.http_origin.is_none();
    let _ = policy;
    let builder = reqwest::Client::builder();
    #[cfg(any(test, feature = "test-support"))]
    let builder = if let Some(origin) = &policy.http_origin {
        let address = std::net::SocketAddr::from((
            [127, 0, 0, 1],
            origin
                .port()
                .ok_or(DownloadError::Network("missing local test port"))?,
        ));
        builder
            .no_proxy()
            .resolve("github.com", address)
            .resolve("localhost", address)
    } else {
        builder
    };
    builder
        .https_only(https_only)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(opts.connect_timeout)
        .read_timeout(IDLE_TIMEOUT)
        .build()
        .map_err(|_| DownloadError::Network("client initialization"))
}

async fn fetch_response(
    client: &reqwest::Client,
    mut url: Url,
    policy: &FetchPolicy,
) -> Result<reqwest::Response, DownloadError> {
    for _ in 0..=policy.redirects() {
        policy.validate(&url)?;
        // Never retain reqwest errors: their Display and Debug may contain
        // signed redirect queries. Only static network diagnostics escape.
        let response = client
            .get(url.clone())
            .send()
            .await
            .map_err(|_| DownloadError::Network("request failed"))?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or(DownloadError::Network("missing redirect location"))?;
            url = url
                .join(location)
                .map_err(|_| DownloadError::Network("invalid redirect location"))?;
            policy.validate(&url)?;
        } else if response.status().is_success() {
            return Ok(response);
        } else {
            return Err(DownloadError::Network("unsuccessful HTTP status"));
        }
    }
    Err(DownloadError::Network("redirect limit exceeded"))
}

trait Source {
    fn content_length(&self) -> Option<u64>;
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, DownloadError>;
}

impl Source for reqwest::Response {
    fn content_length(&self) -> Option<u64> {
        self.content_length()
    }
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, DownloadError> {
        self.chunk()
            .await
            .map(|chunk| chunk.map(|bytes| bytes.to_vec()))
            .map_err(|_| DownloadError::Network("body interrupted"))
    }
}

async fn download_with<S: Source, F: Future<Output = Result<S, DownloadError>>>(
    asset: &PinnedAsset,
    cache_dir: &Path,
    opts: &DownloadOptions,
    cancel: &CancellationToken,
    fetch: impl FnOnce(Url) -> F,
) -> Result<VerifiedArchive, DownloadError> {
    // Lock fields are public; never let a malformed asset name escape the cache.
    if Path::new(&asset.name)
        .file_name()
        .and_then(|name| name.to_str())
        != Some(&asset.name)
        || asset.name.contains(['\\', '\0'])
    {
        return Err(
            io::Error::new(io::ErrorKind::InvalidInput, "invalid locked asset name").into(),
        );
    }
    let url = Url::parse(&asset.url).map_err(|_| DownloadError::Network("invalid locked URL"))?;
    match asset.external_bytes {
        Some(_) => validate_external_url(&url)?,
        None => validate_url(&url)?,
    }
    let cache_dir = cache_dir.to_path_buf();
    let name = asset.name.clone();
    let state = blocking(move || {
        let root = prepare_cache(&cache_dir)?;
        let lock = operation_lock(&root).map_err(|e| match e {
            crate::install::InstallError::Busy => DownloadError::Busy,
            _ => io::Error::other(e).into(),
        })?;
        let part = cache_dir.join(format!("{name}.part"));
        remove_if_exists(&part)?;
        Ok(Arc::new(PartialArchive {
            path: part,
            _lock: lock,
        }))
    })
    .await?;
    let verified = state.path.with_extension("verified");
    let limit = asset
        .external_bytes
        .unwrap_or(opts.max_bytes)
        .min(opts.max_bytes)
        .min(MAX_ARCHIVE_BYTES);
    let worker_cancel = cancel.child_token();
    let _cancel_on_drop = worker_cancel.clone().drop_guard();
    let operation = async {
        let cached_path = verified.clone();
        let token = worker_cancel.clone();
        if let Some(sha256) = disk(state.clone(), move |_| {
            cached_hash(&cached_path, limit, &token)
        })
        .await?
        {
            if hash_matches(&sha256, &asset.sha256) {
                return Ok(VerifiedArchive {
                    path: verified,
                    sha256,
                });
            }
            let path = verified.clone();
            disk(state.clone(), move |_| Ok(remove_if_exists(&path)?)).await?;
        }
        let mut source = fetch(url).await?;
        if source.content_length().is_some_and(|length| length > limit) {
            return Err(DownloadError::TooLarge);
        }
        let mut file = disk(state.clone(), |state| {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let file = options.open(&state.path)?;
            private_file(&file)?;
            Ok(file)
        })
        .await?;
        let mut hash = Sha256::new();
        let mut size = 0u64;
        let total = source.content_length();
        let mut progress = ProgressReporter {
            sender: opts.progress.as_ref(),
            last: None,
        };
        while let Some(chunk) = source.next_chunk().await? {
            if chunk.len() as u64 > limit - size {
                return Err(DownloadError::TooLarge);
            }
            size += chunk.len() as u64;
            let token = worker_cancel.clone();
            (file, hash) = disk(state.clone(), move |_| {
                check_cancel(&token)?;
                file.write_all(&chunk)?;
                hash.update(&chunk);
                Ok((file, hash))
            })
            .await?;
            progress.report(DownloadProgress {
                bytes_done: size,
                bytes_total: total.filter(|t| *t >= size),
            });
        }
        progress
            .finish(DownloadProgress {
                bytes_done: size,
                bytes_total: total.filter(|t| *t >= size),
            })
            .await;
        if asset.external_bytes.is_some_and(|bytes| bytes != size) {
            return Err(DownloadError::Network("wrong size"));
        }
        let sha256 = format!("{:x}", hash.finalize());
        if !hash_matches(&sha256, &asset.sha256) {
            return Err(DownloadError::HashMismatch);
        }
        let token = worker_cancel.clone();
        disk(state.clone(), move |state| {
            check_cancel(&token)?;
            file.sync_all()?;
            drop(file);
            check_cancel(&token)?;
            fs::rename(&state.path, &verified)?;
            Ok(VerifiedArchive {
                path: verified,
                sha256,
            })
        })
        .await
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(DownloadError::Cancelled),
        result = tokio::time::timeout(total_timeout_for(asset.bytes, opts.total_timeout), operation) => {
            result.unwrap_or(Err(DownloadError::Network("total timeout")))
        }
    }
}

fn check_cancel(cancel: &CancellationToken) -> Result<(), DownloadError> {
    if cancel.is_cancelled() {
        Err(DownloadError::Cancelled)
    } else {
        Ok(())
    }
}
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, DownloadError> + Send + 'static,
) -> Result<T, DownloadError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| io::Error::other(e.to_string()))?
}
async fn disk<T: Send + 'static>(
    state: Arc<PartialArchive>,
    work: impl FnOnce(&PartialArchive) -> Result<T, DownloadError> + Send + 'static,
) -> Result<T, DownloadError> {
    // An aborted future cannot release the lock or remove the partial file
    // until its in-flight disk operation has finished.
    blocking(move || work(&state)).await
}

fn validate_url(url: &Url) -> Result<(), DownloadError> {
    let host = url.host_str().unwrap_or("<missing>");
    if url.scheme() == "https"
        && RELEASE_HOSTS.contains(&host)
        && url.username().is_empty()
        && url.password().is_none()
        && url.port_or_known_default() == Some(443)
    {
        Ok(())
    } else {
        Err(DownloadError::Redirect(host.to_owned()))
    }
}

/// A source an embedded lock names outside GitHub: https, no credentials. The host is
/// not restricted (mirrors redirect); the size and sha256 from the lock decide.
fn validate_external_url(url: &Url) -> Result<(), DownloadError> {
    let host = url.host_str().unwrap_or("<missing>");
    if url.scheme() == "https"
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
    {
        Ok(())
    } else {
        Err(DownloadError::Redirect(host.to_owned()))
    }
}

pub(crate) fn hash_matches(actual: &str, expected: &str) -> bool {
    bool::from(actual.as_bytes().ct_eq(expected.as_bytes()))
}

fn private_file(file: &fs::File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn cached_hash(
    path: &Path,
    limit: u64,
    cancel: &CancellationToken,
) -> Result<Option<String>, DownloadError> {
    let mut file = match open_regular(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e)
            if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error())
                || e.kind() == io::ErrorKind::InvalidInput =>
        {
            remove_if_exists(path)?;
            return Ok(None);
        }
        Err(e) => return Err(e.into()),
    };
    if file.metadata()?.len() > limit {
        remove_if_exists(path)?;
        return Ok(None);
    }
    private_file(&file)?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        check_cancel(cancel)?;
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        if size > limit {
            remove_if_exists(path)?;
            return Ok(None);
        }
        hash.update(&buffer[..count]);
    }
    Ok(Some(format!("{:x}", hash.finalize())))
}

fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

struct PartialArchive {
    path: PathBuf,
    _lock: OperationLock,
}

impl Drop for PartialArchive {
    fn drop(&mut self) {
        // Also clean up when the caller drops/aborts the download future.
        let _ = remove_if_exists(&self.path);
    }
}

#[cfg(test)]
mod tests;
