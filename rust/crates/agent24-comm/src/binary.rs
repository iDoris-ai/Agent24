//! Hash-verified Hyphae binaries.
//!
//! `hyphae.lock.json` is Hyphae's published schema-2 `ComponentLock` (ADR-038 D2,
//! copied byte for byte). This crate embeds it ([`HYPHAE_LOCK_JSON`]) and reads
//! only the component id ([`HYPHAE_COMPONENT_ID`]). It must stay free of HTTP
//! clients (COMM-5b), so the strict parser lives in `agent24-components` and
//! agent24d is the one that reads digests, the release location and the signing
//! policy out of it. [`VerifiedBinary::install`] is the
//! *only* way to obtain a [`VerifiedBinary`]: it reads the candidate binary into
//! memory once, hashes those bytes, and — only on a match with the caller's
//! expected digest — has an isolated child write a copy, re-verifies it, and
//! publishes it as mode 0500 in `install_dir`. A copy that already exists there is
//! re-hashed on every call; a mismatch there is a hard error (a tampered
//! copy), never a silent overwrite (COMM-0 r2 decision M9: no TOCTOU window
//! between verifying and executing).

use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};

/// Hyphae's published `hyphae.lock.json` (schema 2), embedded at compile time.
/// Parse it with `agent24_components::ComponentLock::parse`.
pub const HYPHAE_LOCK_JSON: &str = include_str!("../../../../locks/hyphae.lock.json");

/// Component id from the embedded lock's top-level `id`.
pub const HYPHAE_COMPONENT_ID: &str = top_level_string_field(HYPHAE_LOCK_JSON, b"id");

/// Top-level JSON string field. Not a lock parser: schema checks stay in
/// `agent24-components`, which this crate cannot depend on (COMM-5b).
const fn top_level_string_field<'a>(json: &'a str, key: &[u8]) -> &'a str {
    let bytes = json.as_bytes();
    let mut i = 0;
    let mut depth = 0u32;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'"' {
            let start = i + 1;
            i = end_of_json_string(bytes, start);
            let content_end = i.saturating_sub(1);
            if depth == 1 && bytes_eq_range(bytes, start, content_end, key) {
                i = skip_ws(bytes, i);
                if i < bytes.len() && bytes[i] == b':' {
                    i = skip_ws(bytes, i + 1);
                    if i < bytes.len() && bytes[i] == b'"' {
                        let value_start = i + 1;
                        let value_end = end_of_json_string(bytes, value_start);
                        return slice_at(json, value_start, value_end.saturating_sub(1));
                    }
                }
            }
            continue;
        }
        if c == b'{' || c == b'[' {
            depth += 1;
        } else if (c == b'}' || c == b']') && depth > 0 {
            depth -= 1;
        }
        i += 1;
    }
    panic!("hyphae.lock.json is missing a top-level string field")
}

const fn end_of_json_string(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += if i + 1 < bytes.len() { 2 } else { 1 };
            continue;
        }
        if bytes[i] == b'"' {
            return i + 1;
        }
        i += 1;
    }
    i
}

const fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\n' | b'\r' | b'\t') {
        i += 1;
    }
    i
}

const fn bytes_eq_range(bytes: &[u8], start: usize, end: usize, key: &[u8]) -> bool {
    if end < start || end - start != key.len() || end > bytes.len() {
        return false;
    }
    let mut i = 0;
    while i < key.len() {
        if bytes[start + i] != key[i] {
            return false;
        }
        i += 1;
    }
    true
}

const fn slice_at(text: &str, start: usize, end: usize) -> &str {
    let (_, tail) = text.split_at(start);
    let (mid, _) = tail.split_at(end - start);
    mid
}

/// A sha256 digest, compared by raw bytes (not string case).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Sha256Digest(pub [u8; 32]);

impl Sha256Digest {
    /// Parses a 64-character hex string (case-insensitive).
    pub fn from_hex(s: &str) -> Result<Self, BinaryError> {
        let bytes = hex::decode(s.trim()).map_err(|_| BinaryError::BadLockHash)?;
        let array: [u8; 32] = bytes.try_into().map_err(|_| BinaryError::BadLockHash)?;
        Ok(Self(array))
    }

    /// Lowercase hex encoding of the full digest.
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    /// First 16 hex characters (8 bytes) — used for the installed copy's
    /// filename (`hyphae-<short>`), not for verification.
    pub fn short(&self) -> String {
        hex::encode(&self.0[..8])
    }
}

impl std::fmt::Debug for Sha256Digest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Sha256Digest({})", self.to_hex())
    }
}

/// Hashes a byte slice with sha256. Exposed so callers (and tests) that need
/// to compute an expected digest — e.g. for a freshly-built fixture binary —
/// don't have to pull in `sha2` themselves.
pub fn sha256_of(bytes: &[u8]) -> Sha256Digest {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Sha256Digest(out)
}

/// Returns the current platform in the lock's `<os>-<arch>` key format
/// (`darwin-arm64`, `linux-x64`, ...).
pub fn current_platform() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{os}-{arch}")
}

/// A Hyphae binary whose bytes have been verified against an expected
/// sha256. The only way to construct one is [`VerifiedBinary::install`].
/// `Clone` is cheap (a `PathBuf` plus a 32-byte digest) and is used by
/// COMM-2b's `import` flow (`runner::HyphaeRunner::with_home`) to point a
/// second, throwaway [`crate::runner::HyphaeRunner`] at the same verified
/// binary but a different `HOME` (the import staging/verify directories)
/// without re-verifying or re-copying anything.
#[derive(Debug, Clone)]
pub struct VerifiedBinary {
    path: PathBuf,
    sha256: Sha256Digest,
}

impl VerifiedBinary {
    /// Reads `source` into memory once, hashes those bytes, and — only if
    /// they match `expected` — installs a verified copy into `install_dir`
    /// as `hyphae-<sha16>` (mode 0500). Installs in the same directory are
    /// locked; only a complete, re-verified child-written copy is published.
    ///
    /// If a copy already exists at that path it is re-hashed on *every*
    /// call rather than trusted; a mismatch there is reported as
    /// [`BinaryError::HashMismatch`], never silently rewritten.
    pub async fn install(
        source: &Path,
        expected: Sha256Digest,
        install_dir: &Path,
    ) -> Result<Self, BinaryError> {
        if !source.is_absolute() {
            return Err(BinaryError::NotAbsolute(source.to_path_buf()));
        }
        if !install_dir.is_absolute() {
            return Err(BinaryError::NotAbsolute(install_dir.to_path_buf()));
        }
        let source = source.to_path_buf();
        let install_dir = install_dir.to_path_buf();
        tokio::task::spawn_blocking(move || install_blocking(&source, expected, &install_dir))
            .await
            .map_err(|e| BinaryError::Io(io::Error::other(e)))?
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn sha256(&self) -> Sha256Digest {
        self.sha256
    }
}

fn install_blocking(
    source: &Path,
    expected: Sha256Digest,
    install_dir: &Path,
) -> Result<VerifiedBinary, BinaryError> {
    install_blocking_with_io(source, expected, install_dir, &|path, options| {
        options.open(path)
    })
}

fn install_blocking_with_io(
    source: &Path,
    expected: Sha256Digest,
    install_dir: &Path,
    open: &impl Fn(&Path, &OpenOptions) -> io::Result<File>,
) -> Result<VerifiedBinary, BinaryError> {
    let bytes = fs::read(source).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            BinaryError::Missing(source.to_path_buf())
        } else {
            BinaryError::Io(e)
        }
    })?;
    let actual = sha256_of(&bytes);
    if actual != expected {
        return Err(BinaryError::HashMismatch {
            expected: expected.to_hex(),
            actual: actual.to_hex(),
        });
    }

    fs::create_dir_all(install_dir).map_err(BinaryError::Io)?;
    let dest = install_dir.join(format!("hyphae-{}", expected.short()));

    // Keep this lock file: unlinking it would let new callers lock a different inode.
    let lock = open(
        &install_dir.join(".install.lock"),
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32),
    )
    .map_err(BinaryError::Io)?;
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive)
        .map_err(|e| BinaryError::Io(e.into()))?;
    match open(&dest, OpenOptions::new().read(true)) {
        Ok(file) => {
            verify_installed_file(file, expected)?;
            return Ok(VerifiedBinary {
                path: dest,
                sha256: expected,
            });
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(BinaryError::Io(e)),
    }

    let staging = tempfile::Builder::new()
        .prefix(".hyphae-")
        .tempdir_in(install_dir)
        .map_err(BinaryError::Io)?;
    let input = staging.path().join("input");
    let output = staging.path().join("executable");
    let mut file = open(
        &input,
        OpenOptions::new().write(true).create_new(true).mode(0o600),
    )
    .map_err(BinaryError::Io)?;
    file.write_all(&bytes).map_err(BinaryError::Io)?;
    drop(bytes);
    drop(file);
    fs::set_permissions(&input, Permissions::from_mode(0o600)).map_err(BinaryError::Io)?;

    // cp opens the output inode only AFTER exec and does not fork descendants.
    // The parent writes only `input`, a different inode that is never executed.
    // Thus concurrent forks of the daemon cannot inherit an output write fd.
    // Waiting for cp to exit closes its write fd before verification/publication;
    // CLOEXEC, close in the parent, or rename alone cannot provide this guarantee.
    let status = Command::new("/bin/cp")
        .arg(&input)
        .arg(&output)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(BinaryError::Io)?;
    if !status.success() {
        return Err(BinaryError::Io(io::Error::other(format!(
            "binary installer /bin/cp failed: {status}"
        ))));
    }
    let file = open(&output, OpenOptions::new().read(true)).map_err(BinaryError::Io)?;
    let file = verify_installed_file(file, expected)?;
    // fsync through a read-only fd after cp exits: durability needs no write fd
    // in the parent. The output stays non-executable until its hash is verified.
    fs::set_permissions(&output, Permissions::from_mode(0o500)).map_err(BinaryError::Io)?;
    file.sync_all().map_err(BinaryError::Io)?;
    fs::rename(&output, &dest).map_err(BinaryError::Io)?;
    open(install_dir, OpenOptions::new().read(true))
        .and_then(|dir| dir.sync_all())
        .map_err(BinaryError::Io)?;
    Ok(VerifiedBinary {
        path: dest,
        sha256: expected,
    })
}

fn verify_installed_file(mut file: File, expected: Sha256Digest) -> Result<File, BinaryError> {
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(BinaryError::Io)?;
    let actual = sha256_of(&bytes);
    if actual != expected {
        return Err(BinaryError::HashMismatch {
            expected: expected.to_hex(),
            actual: actual.to_hex(),
        });
    }
    Ok(file)
}

#[derive(Debug, thiserror::Error)]
pub enum BinaryError {
    #[error("path is not absolute: {0:?}")]
    NotAbsolute(PathBuf),
    #[error("binary not found: {0:?}")]
    Missing(PathBuf),
    #[error("hash mismatch: expected {expected}, got {actual}")]
    HashMismatch { expected: String, actual: String },
    #[error("hyphae.lock.json entry is not a valid sha256 hex string")]
    BadLockHash,
    #[error("no verified binary for platform {0}")]
    NoLockForPlatform(String),
    #[error("io error: {0}")]
    Io(#[source] io::Error),
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    const SAMPLE_SHA: &str = "bc30dcf7bcf8b5c1865a3e995518c2bdab224bd8d6a3a064c4d7fc780de5e2b7";

    #[test]
    fn component_id_matches_the_strict_lock_parser() {
        let lock = agent24_components::ComponentLock::parse(HYPHAE_LOCK_JSON).unwrap();
        assert_eq!(HYPHAE_COMPONENT_ID, lock.id);
    }

    #[test]
    fn install_parent_never_opens_executable_inode_for_writing() {
        use std::cell::RefCell;
        use std::os::unix::fs::MetadataExt;

        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        let bytes = b"verified executable bytes";
        fs::write(&source, bytes).unwrap();
        let opens = RefCell::new(Vec::new());
        let installed = install_blocking_with_io(
            &source,
            sha256_of(bytes),
            &tmp.path().join("bin"),
            &|path, options| {
                let file = options.open(path)?;
                let meta = file.metadata()?;
                opens.borrow_mut().push((
                    meta.dev(),
                    meta.ino(),
                    rustix::fs::fcntl_getfl(&file)?.contains(rustix::fs::OFlags::WRONLY)
                        || rustix::fs::fcntl_getfl(&file)?.contains(rustix::fs::OFlags::RDWR),
                ));
                Ok(file)
            },
        )
        .unwrap();
        let meta = fs::metadata(installed.path()).unwrap();
        let opens = opens.borrow();
        assert!(!opens.is_empty());
        assert!(opens.iter().any(|entry| entry.2));
        assert!(
            opens.iter().any(|&(dev, ino, writable)| {
                !writable && (dev, ino) == (meta.dev(), meta.ino())
            })
        );
        assert_eq!(meta.permissions().mode() & 0o777, 0o500);
        assert!(
            opens.iter().all(|&(dev, ino, writable)| {
                !writable || (dev, ino) != (meta.dev(), meta.ino())
            }),
            "parent opened the executable inode for writing: {opens:?}"
        );
        assert_eq!(
            sha256_of(&fs::read(installed.path()).unwrap()),
            sha256_of(bytes)
        );
    }

    #[test]
    fn install_rechecks_child_output_before_publication() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        fs::write(&source, b"expected bytes").unwrap();
        let expected = sha256_of(b"expected bytes");
        let dir = tmp.path().join("bin");
        let err = install_blocking_with_io(&source, expected, &dir, &|path, options| {
            // Corrupt the child output before the parent's verification read.
            if path.file_name().unwrap() == "executable" {
                fs::write(path, b"corrupt copy").unwrap();
            }
            options.open(path)
        })
        .unwrap_err();
        assert!(matches!(err, BinaryError::HashMismatch { .. }));
        assert!(!dir.join(format!("hyphae-{}", expected.short())).exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1); // Only the persistent lock.
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_installs_publish_one_complete_inode() {
        use std::os::unix::fs::MetadataExt;

        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        fs::write(&source, b"concurrent install").unwrap();
        let expected = sha256_of(b"concurrent install");
        let dir = tmp.path().join("bin");
        let mut installs = Vec::new();
        for _ in 0..8 {
            let (source, dir) = (source.clone(), dir.clone());
            installs.push(tokio::spawn(async move {
                let binary = VerifiedBinary::install(&source, expected, &dir)
                    .await
                    .unwrap();
                assert_eq!(sha256_of(&fs::read(binary.path()).unwrap()), expected);
                fs::metadata(binary.path()).unwrap().ino()
            }));
        }
        let inode = installs.remove(0).await.unwrap();
        for install in installs {
            assert_eq!(install.await.unwrap(), inode);
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn linux_installs_execute_under_concurrent_fork_pressure() {
        use std::os::unix::process::CommandExt;
        use std::sync::Barrier;
        use std::sync::atomic::{AtomicBool, Ordering};

        const INSTALLS: usize = 100;
        let tmp = tempfile::tempdir().unwrap();
        // Use an ELF executable: shell scripts would exercise the interpreter.
        let source = Path::new("/bin/true");
        let expected = sha256_of(&fs::read(source).unwrap());
        let stop = AtomicBool::new(false);
        let ready = Barrier::new(5);
        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        ready.wait();
                        let mut forks = 0;
                        while !stop.load(Ordering::Acquire) {
                            // Setting uid forces Rust's Linux spawn path through fork,
                            // rather than posix_spawn. No credential change is needed.
                            assert!(
                                Command::new("/bin/true")
                                    .uid(rustix::process::getuid().as_raw())
                                    .status()
                                    .unwrap()
                                    .success()
                            );
                            forks += 1;
                        }
                        forks
                    })
                })
                .collect();
            ready.wait();
            let result = (|| {
                for n in 0..INSTALLS {
                    let binary =
                        install_blocking(source, expected, &tmp.path().join(n.to_string()))?;
                    let status = Command::new(binary.path())
                        .status()
                        .map_err(BinaryError::Io)?;
                    if !status.success() {
                        return Err(BinaryError::Io(io::Error::other(format!(
                            "installation {n}: {status}"
                        ))));
                    }
                }
                Ok::<_, BinaryError>(())
            })();
            stop.store(true, Ordering::Release);
            for worker in workers {
                assert!(worker.join().unwrap() > 0);
            }
            result.unwrap();
        });
    }

    #[test]
    fn digest_hex_roundtrip() {
        let digest = Sha256Digest::from_hex(SAMPLE_SHA).unwrap();
        assert_eq!(digest.to_hex(), SAMPLE_SHA);
        assert_eq!(digest.short(), &SAMPLE_SHA[..16]);
    }

    #[test]
    fn digest_from_hex_rejects_garbage() {
        assert!(Sha256Digest::from_hex("not-hex").is_err());
        assert!(Sha256Digest::from_hex("ab").is_err()); // too short
    }

    #[test]
    fn debug_shows_hex_not_bytes() {
        let digest = Sha256Digest::from_hex(SAMPLE_SHA).unwrap();
        assert_eq!(format!("{digest:?}"), format!("Sha256Digest({SAMPLE_SHA})"));
    }

    async fn write_fixture(dir: &Path, name: &str, content: &[u8]) -> PathBuf {
        let path = dir.join(name);
        tokio::fs::write(&path, content).await.unwrap();
        path
    }

    #[tokio::test]
    async fn install_rejects_relative_source() {
        let err = VerifiedBinary::install(
            Path::new("relative/hyphae"),
            Sha256Digest::from_hex(SAMPLE_SHA).unwrap(),
            Path::new("/tmp"),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, BinaryError::NotAbsolute(_)));
    }

    #[tokio::test]
    async fn install_accepts_matching_bytes_and_rejects_one_byte_change() {
        let tmp = tempfile::tempdir().unwrap();
        let source_dir = tmp.path().join("src");
        let install_dir = tmp.path().join("bin");
        tokio::fs::create_dir_all(&source_dir).await.unwrap();

        let content = b"hyphae-binary-fixture-bytes".to_vec();
        let expected = sha256_of(&content);
        let source = write_fixture(&source_dir, "hyphae", &content).await;

        let verified = VerifiedBinary::install(&source, expected, &install_dir)
            .await
            .unwrap();
        assert_eq!(verified.sha256(), expected);
        assert!(verified.path().starts_with(&install_dir));

        // Flip one byte: must be rejected, not silently accepted.
        let mut tampered = content.clone();
        tampered[0] ^= 0x01;
        let tampered_source = write_fixture(&source_dir, "hyphae-bad", &tampered).await;
        let err = VerifiedBinary::install(&tampered_source, expected, &install_dir)
            .await
            .unwrap_err();
        assert!(matches!(err, BinaryError::HashMismatch { .. }));
    }

    #[tokio::test]
    async fn install_reverifies_existing_copy_and_reuses_it() {
        let tmp = tempfile::tempdir().unwrap();
        let source_dir = tmp.path().join("src");
        let install_dir = tmp.path().join("bin");
        tokio::fs::create_dir_all(&source_dir).await.unwrap();

        let content = b"second-install-fixture".to_vec();
        let expected = sha256_of(&content);
        let source = write_fixture(&source_dir, "hyphae", &content).await;

        let first = VerifiedBinary::install(&source, expected, &install_dir)
            .await
            .unwrap();
        let second = VerifiedBinary::install(&source, expected, &install_dir)
            .await
            .unwrap();
        assert_eq!(first.path(), second.path());
    }

    #[tokio::test]
    async fn install_rejects_tampered_existing_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let source_dir = tmp.path().join("src");
        let install_dir = tmp.path().join("bin");
        tokio::fs::create_dir_all(&source_dir).await.unwrap();
        tokio::fs::create_dir_all(&install_dir).await.unwrap();

        let content = b"tamper-after-install".to_vec();
        let expected = sha256_of(&content);
        let source = write_fixture(&source_dir, "hyphae", &content).await;
        let verified = VerifiedBinary::install(&source, expected, &install_dir)
            .await
            .unwrap();

        // Simulate tampering with the installed copy after the fact: the
        // next install() call must re-hash it and reject the stale copy
        // rather than trusting the filename.
        let mut perms = tokio::fs::metadata(verified.path())
            .await
            .unwrap()
            .permissions();
        perms.set_mode(0o600);
        tokio::fs::set_permissions(verified.path(), perms)
            .await
            .unwrap();
        tokio::fs::write(verified.path(), b"corrupted bytes, same filename")
            .await
            .unwrap();

        let err = VerifiedBinary::install(&source, expected, &install_dir)
            .await
            .unwrap_err();
        assert!(matches!(err, BinaryError::HashMismatch { .. }));
    }

    #[tokio::test]
    async fn install_reports_missing_source() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("does-not-exist").join("hyphae");
        let install_dir = tmp.path().join("bin");
        let err = VerifiedBinary::install(
            &missing,
            Sha256Digest::from_hex(SAMPLE_SHA).unwrap(),
            &install_dir,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, BinaryError::Missing(_)));
    }
}
