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

/// Shared roots and the account home. These are never a dedicated Agent24
/// directory, even when `AGENT24_DATA_DIR` names one of them.
#[cfg(unix)]
fn refuses_mode_change(path: &Path) -> bool {
    let Some(path) = lexical_absolute(path) else {
        return true;
    };
    if SHARED_ROOTS.iter().any(|root| path == Path::new(root)) {
        return true;
    }
    for key in ["HOME", "LOCALAPPDATA"] {
        if let Some(home) = std::env::var_os(key)
            && let Some(home) = lexical_absolute(Path::new(&home))
            && path == home
        {
            return true;
        }
    }
    false
}

/// Create `dir` as a dedicated Agent24 directory, or tighten one that already
/// exists. On Unix a new directory is created mode `0700` (umask cannot add
/// bits). An existing real directory is set to `0700` before the caller opens
/// anything inside it.
///
/// Only `dir` itself is changed. Missing parents are created with the process
/// umask and are never chmod'd. A symlink is refused rather than followed.
/// `HOME`, `/tmp`, and other shared roots are refused with no filesystem
/// change. Non-Unix platforms only create the directory; they have no Unix
/// mode bits to set.
pub fn ensure_owner_only_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        if refuses_mode_change(dir) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "refusing to change permissions of {}: not a dedicated Agent24 directory",
                    dir.display()
                ),
            ));
        }
        unix_ensure_owner_only_dir(dir)
    }
    #[cfg(not(unix))]
    {
        // No Unix mode bits. Creating the directory is the whole operation.
        std::fs::create_dir_all(dir)
    }
}

#[cfg(unix)]
fn unix_ensure_owner_only_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => restrict_existing_dir(dir, &meta),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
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
                    restrict_existing_dir(dir, &std::fs::symlink_metadata(dir)?)
                }
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn restrict_existing_dir(dir: &Path, meta: &std::fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to change permissions of {}: not a real directory",
                dir.display()
            ),
        ));
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// Lexical cleanup only. Does not touch the filesystem, so a forbidden path
/// is rejected before any permission change. Unix paths only.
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

/// Exact shared directories. A custom data directory *under* one of these
/// (for example `/tmp/agent24-data`) is not listed and may be restricted.
#[cfg(unix)]
const SHARED_ROOTS: &[&str] = &[
    "/",
    "/tmp",
    "/private/tmp",
    "/var/tmp",
    "/private/var/tmp",
    "/var/folders",
    "/private/var/folders",
    "/Users",
    "/home",
    "/private",
    "/private/var",
    "/var",
    "/usr",
    "/opt",
    "/etc",
    "/bin",
    "/sbin",
    "/System",
    "/Library",
    "/Applications",
    "/Volumes",
    "/dev",
    "/proc",
];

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
    fn shared_roots_and_home_are_refused_by_path_alone() {
        for path in [
            "/tmp",
            "/private/tmp",
            "/var/tmp",
            "/",
            "/Users",
            "/tmp/../tmp",
        ] {
            assert!(
                super::refuses_mode_change(Path::new(path)),
                "{path} must not be chmod'd"
            );
        }
        assert!(!super::refuses_mode_change(Path::new(
            "/tmp/agent24-dedicated"
        )));
        assert!(super::refuses_mode_change(Path::new("relative/data")));
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(&home);
            assert!(super::refuses_mode_change(&home));
            assert!(!super::refuses_mode_change(&home.join(".agent24")));
            assert!(!super::refuses_mode_change(&home.join("custom-agent24")));
        }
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
    fn existing_dedicated_directory_is_tightened_without_touching_its_parent() {
        let parent = scratch("existing");
        set_mode(&parent, 0o755);
        let data = parent.join("custom-root");
        std::fs::create_dir(&data).unwrap();
        set_mode(&data, 0o755);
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
