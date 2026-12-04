//! The single platform data-directory resolver (ADR-037 decision 3).
//!
//! Shell and daemon share one rule, mirrored by `apps/desktop/src/main/data-dir.ts`
//! and locked to it by `protocol/fixtures/data-dir/cases.json`:
//!
//! 1. `AGENT24_DATA_DIR` (non-empty, absolute for the target platform) wins, as-is.
//! 2. macOS / Linux: `$HOME/.agent24` (unchanged since v0.1; no XDG migration).
//! 3. Windows: `%LOCALAPPDATA%\Agent24`. A missing / empty / relative
//!    `LOCALAPPDATA` is an error — it never falls back to `HOME`.
//!
//! Everything lives under it: discovery file, endpoints, logs, `os/<name>/`
//! (a manifest's `~/.agent24/os/<name>/` means `<data_dir>/os/<name>/`).

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

/// Environment variable that overrides the data root (MAINT-03).
pub const DATA_DIR_ENV: &str = "AGENT24_DATA_DIR";

/// Target platform of a resolution. Explicit so tests (and the shared
/// fixture) can exercise every branch on any host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Macos,
    Linux,
    Windows,
}

impl Platform {
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::Macos
        } else {
            Self::Linux
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DataDirError {
    #[error("HOME is not set (or empty); set it or AGENT24_DATA_DIR")]
    HomeUnset,
    #[error("LOCALAPPDATA is not set (or empty / relative); set it or AGENT24_DATA_DIR")]
    LocalAppDataUnset,
}

impl DataDirError {
    /// Stable code shared with the TS implementation and the fixture.
    pub const fn code(self) -> &'static str {
        match self {
            Self::HomeUnset => "home_unset",
            Self::LocalAppDataUnset => "localappdata_unset",
        }
    }
}

/// Absolute-ness for the *target* platform, independent of the host.
fn is_absolute(platform: Platform, s: &str) -> bool {
    match platform {
        Platform::Windows => {
            let b = s.as_bytes();
            let drive = b.len() >= 3
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && (b[2] == b'\\' || b[2] == b'/');
            drive || s.starts_with("\\\\")
        }
        _ => s.starts_with('/'),
    }
}

/// Pure resolution. Non-UTF-8 values are treated as unset.
pub fn data_dir_from(
    platform: Platform,
    data_dir: Option<OsString>,
    home: Option<OsString>,
    local_app_data: Option<OsString>,
) -> Result<PathBuf, DataDirError> {
    let text = |v: Option<OsString>| {
        v.and_then(|v| v.into_string().ok())
            .filter(|v| !v.is_empty())
    };
    if let Some(dir) = text(data_dir)
        && is_absolute(platform, &dir)
    {
        return Ok(PathBuf::from(dir));
    }
    match platform {
        Platform::Windows => {
            let base = text(local_app_data)
                .filter(|b| is_absolute(platform, b))
                .ok_or(DataDirError::LocalAppDataUnset)?;
            let base = base.trim_end_matches(['\\', '/']);
            Ok(PathBuf::from(format!("{base}\\Agent24")))
        }
        Platform::Macos | Platform::Linux => {
            let home = text(home).ok_or(DataDirError::HomeUnset)?;
            // Literal concatenation: no `..`/`.` folding, host-independent.
            let home = home.trim_end_matches('/');
            Ok(PathBuf::from(format!("{home}/.agent24")))
        }
    }
}

/// The data root for this process (reads the real environment).
pub fn data_dir() -> Result<PathBuf, DataDirError> {
    data_dir_from(
        Platform::current(),
        std::env::var_os(DATA_DIR_ENV),
        std::env::var_os("HOME"),
        std::env::var_os("LOCALAPPDATA"),
    )
}

/// Create `dir` as a dedicated Agent24 directory, or tighten one that already
/// exists. On Unix a new directory is created mode `0700` (umask cannot add
/// bits). An existing dedicated directory is set to `0700` before the caller
/// opens anything inside it.
///
/// Only `dir` itself is changed. Missing parents keep the process umask.
/// A symlink is refused rather than followed. Parent symlinks are resolved
/// before the home / shared-root check, so an alias of `HOME` or `/tmp` is
/// still refused. An existing directory that already holds other files, is
/// not owner-only, and has no Agent24 persistence marker is refused with its
/// mode and contents left as they were.
///
/// Non-Unix platforms only create the directory.
pub fn ensure_owner_only_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        unix_ensure(dir, false)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// Service logs directory. Symlinks, home, and shared roots are refused the
/// same way as [`ensure_owner_only_dir`]. An existing logs directory is still
/// tightened when it already contains this user's log files.
pub fn ensure_owner_only_log_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        unix_ensure(dir, true)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

#[cfg(unix)]
fn refuse(path: &Path, reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "refusing to change permissions of {}: {reason}",
            path.display()
        ),
    )
}

#[cfg(unix)]
fn unix_ensure(dir: &Path, logs: bool) -> io::Result<()> {
    let Some(cleaned) = lexical_absolute(dir) else {
        return Err(refuse(dir, "not a dedicated Agent24 directory"));
    };
    match std::fs::symlink_metadata(&cleaned) {
        Ok(meta) => finish_existing(&cleaned, &meta, logs),
        Err(error) if error.kind() == io::ErrorKind::NotFound => create_private(&cleaned, logs),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn create_private(dir: &Path, logs: bool) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if is_shared_or_home(&resolve_missing(dir)?)? {
        return Err(refuse(dir, "not a dedicated Agent24 directory"));
    }
    if let Some(parent) = dir.parent()
        && !parent.as_os_str().is_empty()
        && !parent.try_exists()?
    {
        // Parents keep the process umask. Never `set_permissions` here.
        std::fs::create_dir_all(parent)?;
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    match builder.create(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            finish_existing(dir, &std::fs::symlink_metadata(dir)?, logs)
        }
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn finish_existing(dir: &Path, meta: &std::fs::Metadata, logs: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(refuse(dir, "not a real directory"));
    }
    let resolved = std::fs::canonicalize(dir)?;
    if is_shared_or_home(&resolved)? {
        return Err(refuse(dir, "not a dedicated Agent24 directory"));
    }
    if !logs && !may_tighten_existing(dir, &resolved, meta)? {
        return Err(refuse(
            dir,
            "choose a dedicated Agent24 directory; this one already has other files and is not owner-only, so its mode and contents were left unchanged",
        ));
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// Files Agent24 itself leaves in a data root. A directory named like
/// `Documents` or a project tree does not have these. A symlink does not count.
#[cfg(unix)]
const PERSISTENCE_MARKERS: &[&str] = &[
    "daemon.json",
    "daemon.lock",
    "daemon.singleton.lock",
    "agent24.db",
    "memory.db",
];

#[cfg(unix)]
fn may_tighten_existing(dir: &Path, resolved: &Path, meta: &std::fs::Metadata) -> io::Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    // FU: a wide directory whose only extra entry is `.DS_Store` is refused.
    if is_standard_root(resolved)? || has_persistence_marker(dir)? || is_empty_dir(dir)? {
        return Ok(true);
    }
    Ok(meta.permissions().mode() & 0o077 == 0)
}

#[cfg(unix)]
fn has_persistence_marker(dir: &Path) -> io::Result<bool> {
    for name in PERSISTENCE_MARKERS {
        match std::fs::symlink_metadata(dir.join(name)) {
            Ok(meta) if meta.file_type().is_symlink() => {}
            Ok(meta) if meta.is_file() => return Ok(true),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

#[cfg(unix)]
fn is_empty_dir(dir: &Path) -> io::Result<bool> {
    match std::fs::read_dir(dir)?.next() {
        None => Ok(true),
        Some(Ok(_)) => Ok(false),
        Some(Err(error)) => Err(error),
    }
}

/// Default `<home>/.agent24` (or `%LOCALAPPDATA%\Agent24`), ignoring
/// `AGENT24_DATA_DIR`. Compared after parent aliases are resolved.
#[cfg(unix)]
fn is_standard_root(resolved: &Path) -> io::Result<bool> {
    let Ok(standard) = data_dir_from(
        Platform::current(),
        None,
        std::env::var_os("HOME"),
        std::env::var_os("LOCALAPPDATA"),
    ) else {
        return Ok(false);
    };
    Ok(resolve_identity(&standard)? == resolved)
}

/// Home, and directories that are shared by more than one person or product.
/// A dedicated directory *under* one of these may still be tightened.
#[cfg(unix)]
fn is_shared_or_home(resolved: &Path) -> io::Result<bool> {
    if resolved == Path::new("/") {
        return Ok(true);
    }
    for key in ["HOME", "LOCALAPPDATA"] {
        if let Some(value) = std::env::var_os(key) {
            let path = PathBuf::from(value);
            if path.is_absolute()
                && let Ok(home) = resolve_identity(&path)
                && home == resolved
            {
                return Ok(true);
            }
        }
    }
    let Some(parent) = resolved.parent() else {
        return Ok(true);
    };
    if parent == Path::new("/") || parent == Path::new("/private") {
        return Ok(true);
    }
    Ok(resolved == Path::new("/var/tmp")
        || resolved == Path::new("/private/var/tmp")
        || resolved == Path::new("/var/folders")
        || resolved == Path::new("/private/var/folders"))
}

/// Lexical cleanup, then the real directory after parent symlinks.
#[cfg(unix)]
fn resolve_identity(path: &Path) -> io::Result<PathBuf> {
    let Some(cleaned) = lexical_absolute(path) else {
        return Err(refuse(path, "not a dedicated Agent24 directory"));
    };
    match std::fs::symlink_metadata(&cleaned) {
        Ok(meta) if meta.file_type().is_symlink() || meta.is_dir() => {
            std::fs::canonicalize(&cleaned)
        }
        Ok(_) => Err(refuse(&cleaned, "not a real directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => resolve_missing(&cleaned),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn resolve_missing(cleaned: &Path) -> io::Result<PathBuf> {
    let mut pending = Vec::new();
    let mut cursor = cleaned.to_path_buf();
    loop {
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.file_type().is_symlink() || meta.is_dir() => {
                let mut resolved = std::fs::canonicalize(&cursor)?;
                for name in pending.iter().rev() {
                    resolved.push(name);
                }
                return Ok(resolved);
            }
            Ok(_) => return Err(refuse(&cursor, "not a real directory")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let Some(name) = cursor.file_name().map(|name| name.to_os_string()) else {
                    return Ok(PathBuf::from("/"));
                };
                let Some(parent) = cursor.parent().map(Path::to_path_buf) else {
                    return Ok(PathBuf::from("/"));
                };
                if parent == cursor {
                    return Ok(PathBuf::from("/"));
                }
                pending.push(name);
                cursor = parent;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Lexical cleanup only. Does not touch the filesystem. Unix paths only.
#[cfg(unix)]
fn lexical_absolute(path: &Path) -> Option<PathBuf> {
    use std::path::Component;
    if !path.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if out.components().count() > 1 {
                    out.pop();
                }
            }
            Component::RootDir => out.push(component.as_os_str()),
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push("/");
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[derive(serde::Deserialize)]
    struct Fixture {
        cases: Vec<Case>,
    }
    #[derive(serde::Deserialize)]
    struct Case {
        name: String,
        platform: String,
        env: std::collections::HashMap<String, String>,
        expect: Expect,
    }
    #[derive(serde::Deserialize)]
    struct Expect {
        path: Option<String>,
        error: Option<String>,
    }

    #[test]
    fn matches_shared_cross_language_fixture() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../protocol/fixtures/data-dir/cases.json");
        let fx: Fixture = serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap();
        assert!(fx.cases.len() >= 20, "fixture unexpectedly small");
        for c in fx.cases {
            let platform = match c.platform.as_str() {
                "macos" => Platform::Macos,
                "linux" => Platform::Linux,
                "windows" => Platform::Windows,
                other => panic!("{}: unknown platform {other}", c.name),
            };
            let get = |k: &str| c.env.get(k).map(OsString::from);
            let got = data_dir_from(
                platform,
                get(DATA_DIR_ENV),
                get("HOME"),
                get("LOCALAPPDATA"),
            );
            match (&c.expect.path, &c.expect.error) {
                (Some(path), None) => assert_eq!(
                    got.as_ref().map(|p| p.to_str().unwrap().to_owned()),
                    Ok(path.clone()),
                    "{}",
                    c.name
                ),
                (None, Some(code)) => {
                    assert_eq!(got.unwrap_err().code(), code, "{}", c.name);
                }
                _ => panic!("{}: expect needs exactly one of path/error", c.name),
            }
        }
    }

    /// Regression: existing mac/Linux users keep `~/.agent24`.
    #[test]
    fn default_path_is_unchanged_for_mac_and_linux() {
        for platform in [Platform::Macos, Platform::Linux] {
            assert_eq!(
                data_dir_from(platform, None, Some("/home/u".into()), None),
                Ok(PathBuf::from("/home/u/.agent24"))
            );
        }
    }

    #[test]
    fn data_dir_reads_the_real_environment() {
        assert_eq!(
            data_dir(),
            data_dir_from(
                Platform::current(),
                std::env::var_os(DATA_DIR_ENV),
                std::env::var_os("HOME"),
                std::env::var_os("LOCALAPPDATA"),
            )
        );
    }

    #[cfg(unix)]
    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("a24-data-dir-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn shared_roots_and_home_are_refused_without_a_mode_change() {
        for path in [
            "/",
            "/tmp",
            "/private/tmp",
            "/var/tmp",
            "/tmp/../tmp",
            "/Users",
            "/usr",
            "/opt",
        ] {
            let resolved = super::resolve_identity(Path::new(path)).unwrap();
            assert!(
                super::is_shared_or_home(&resolved).unwrap(),
                "{path} -> {} must not be chmod'd",
                resolved.display()
            );
        }
        let real_tmp = std::fs::canonicalize("/tmp").unwrap();
        let before = mode_of(&real_tmp);
        assert!(super::ensure_owner_only_dir(Path::new("/tmp")).is_err());
        assert!(super::ensure_owner_only_dir(&real_tmp).is_err());
        let after = mode_of(&real_tmp);
        if after != before {
            set_mode(&real_tmp, before);
        }
        assert_eq!(after, before, "shared temp directory was chmod'd");
        assert!(super::ensure_owner_only_dir(Path::new("relative/data")).is_err());
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let home_id = super::resolve_identity(&home).unwrap();
        assert!(super::is_shared_or_home(&home_id).unwrap());
        assert!(
            super::is_standard_root(&super::resolve_identity(&home.join(".agent24")).unwrap())
                .unwrap()
        );
        assert!(
            !super::is_standard_root(&super::resolve_identity(&home.join("Documents")).unwrap())
                .unwrap()
        );
        // Read-only: do not create or chmod anything under the real home.
        assert!(
            !super::is_shared_or_home(
                &super::resolve_identity(&home.join("custom-agent24")).unwrap()
            )
            .unwrap()
        );
    }

    #[test]
    #[cfg(unix)]
    fn new_dedicated_directory_is_0700_and_its_parent_is_not_chmodded() {
        let parent = scratch("new");
        set_mode(&parent, 0o755);
        let data = parent.join(".agent24");
        super::ensure_owner_only_dir(&data).unwrap();
        assert_eq!(mode_of(&data), 0o700);
        assert_eq!(mode_of(&parent), 0o755);
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    #[cfg(unix)]
    fn empty_custom_directory_is_tightened_without_touching_its_parent() {
        let parent = scratch("empty");
        set_mode(&parent, 0o755);
        let data = parent.join("custom-root");
        std::fs::create_dir(&data).unwrap();
        set_mode(&data, 0o755);
        super::ensure_owner_only_dir(&data).unwrap();
        assert_eq!(mode_of(&data), 0o700);
        assert_eq!(mode_of(&parent), 0o755);
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    #[cfg(unix)]
    fn marked_custom_directory_is_tightened_and_keeps_its_files() {
        let parent = scratch("marked");
        set_mode(&parent, 0o755);
        let data = parent.join("custom-root");
        std::fs::create_dir(&data).unwrap();
        set_mode(&data, 0o755);
        std::fs::write(data.join("agent24.db"), "db").unwrap();
        std::fs::write(data.join("keep.txt"), "kept").unwrap();
        super::ensure_owner_only_dir(&data).unwrap();
        assert_eq!(mode_of(&data), 0o700);
        assert_eq!(mode_of(&parent), 0o755);
        assert_eq!(
            std::fs::read_to_string(data.join("keep.txt")).unwrap(),
            "kept"
        );
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    #[cfg(unix)]
    fn owner_only_custom_directory_with_user_files_keeps_working() {
        let parent = scratch("owner");
        set_mode(&parent, 0o755);
        let data = parent.join("custom-root");
        std::fs::create_dir(&data).unwrap();
        set_mode(&data, 0o700);
        std::fs::write(data.join("notes.txt"), "kept").unwrap();
        super::ensure_owner_only_dir(&data).unwrap();
        assert_eq!(mode_of(&data), 0o700);
        assert_eq!(mode_of(&parent), 0o755);
        assert_eq!(
            std::fs::read_to_string(data.join("notes.txt")).unwrap(),
            "kept"
        );
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    #[cfg(unix)]
    fn wide_unmarked_directory_is_refused_and_left_unchanged() {
        let parent = scratch("foreign");
        set_mode(&parent, 0o755);
        let data = parent.join("Documents");
        std::fs::create_dir(&data).unwrap();
        set_mode(&data, 0o755);
        std::fs::write(data.join("report.txt"), "mine").unwrap();
        let err = super::ensure_owner_only_dir(&data).unwrap_err();
        assert!(
            err.to_string()
                .contains("choose a dedicated Agent24 directory"),
            "{err}"
        );
        assert_eq!(mode_of(&data), 0o755);
        assert_eq!(mode_of(&parent), 0o755);
        assert_eq!(
            std::fs::read_to_string(data.join("report.txt")).unwrap(),
            "mine"
        );
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    #[cfg(unix)]
    fn parent_symlink_cannot_hide_a_foreign_directory_or_a_marked_one() {
        let root = scratch("alias");
        set_mode(&root, 0o755);
        let docs = root.join("Documents");
        std::fs::create_dir(&docs).unwrap();
        set_mode(&docs, 0o755);
        std::fs::write(docs.join("report.txt"), "mine").unwrap();
        let marked = root.join("custom");
        std::fs::create_dir(&marked).unwrap();
        set_mode(&marked, 0o755);
        std::fs::write(marked.join("agent24.db"), "db").unwrap();
        std::fs::write(marked.join("keep.txt"), "kept").unwrap();
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();

        let via_docs = alias.join("Documents");
        let err = super::ensure_owner_only_dir(&via_docs).unwrap_err();
        assert!(err.to_string().contains("dedicated"), "{err}");
        assert_eq!(mode_of(&docs), 0o755);
        assert_eq!(
            std::fs::read_to_string(docs.join("report.txt")).unwrap(),
            "mine"
        );
        let resolved = super::resolve_identity(&via_docs).unwrap();
        assert_eq!(resolved, std::fs::canonicalize(&docs).unwrap());
        assert!(!super::is_shared_or_home(&resolved).unwrap());

        super::ensure_owner_only_dir(&alias.join("custom")).unwrap();
        assert_eq!(mode_of(&marked), 0o700);
        assert_eq!(mode_of(&root), 0o755);
        assert_eq!(
            std::fs::read_to_string(marked.join("keep.txt")).unwrap(),
            "kept"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[cfg(unix)]
    fn a_symlinked_marker_does_not_dedicate_a_wide_directory() {
        let root = scratch("fake-marker");
        let data = root.join("project");
        std::fs::create_dir(&data).unwrap();
        set_mode(&data, 0o755);
        let real = root.join("real.db");
        std::fs::write(&real, "db").unwrap();
        std::os::unix::fs::symlink(&real, data.join("agent24.db")).unwrap();
        std::fs::write(data.join("main.rs"), "fn main() {}").unwrap();
        assert!(super::ensure_owner_only_dir(&data).is_err());
        assert_eq!(mode_of(&data), 0o755);
        assert_eq!(
            std::fs::read_to_string(data.join("main.rs")).unwrap(),
            "fn main() {}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[cfg(unix)]
    fn custom_leaf_is_restricted_and_upper_directories_stay_as_they_were() {
        let grand = scratch("custom");
        set_mode(&grand, 0o755);
        let leaf = grand.join("missing-mid").join("agent24-data");
        super::ensure_owner_only_dir(&leaf).unwrap();
        assert_eq!(mode_of(&leaf), 0o700);
        assert_eq!(mode_of(&grand), 0o755);
        let _ = std::fs::remove_dir_all(&grand);
    }

    #[test]
    #[cfg(unix)]
    fn a_symlink_is_not_followed() {
        let parent = scratch("link");
        let real = parent.join("real");
        std::fs::create_dir(&real).unwrap();
        set_mode(&real, 0o755);
        let link = parent.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(super::ensure_owner_only_dir(&link).is_err());
        assert_eq!(mode_of(&real), 0o755);
        let _ = std::fs::remove_dir_all(&parent);
    }
}
