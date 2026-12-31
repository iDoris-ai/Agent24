//! File-descriptor checks shared by the download and installation boundaries.
//! Managed layout (ADR-038 D1): `<data>/components/<id>/<version>/`, with the
//! per-component root (`components/<id>`) owning the operation lock and cache.

use rustix::fs::{Mode, OFlags, open};
use std::{
    fs::{self, File},
    io,
    path::{Component, Path, PathBuf},
};

pub fn open_regular(path: &Path) -> io::Result<File> {
    open_checked(path, Owner::Kernel)
}

/// [`open_regular`] for an archive shipped with the app (COMPONENT-SPEC-v1 J-18): the
/// file may belong to another user (an app copied in by another administrator, or
/// installed as root). Everything else is checked the same way: no symbolic link, a
/// regular file, one link. Its bytes are pinned by the lock's size and sha256; the
/// owner is not what it is trusted for.
pub fn open_bundled(path: &Path) -> io::Result<File> {
    open_checked(path, Owner::Any)
}

/// Whose file [`open_checked`] accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Owner {
    /// Only the kernel's own (the verified cache, installed releases).
    Kernel,
    /// Anyone's (the bundled-archive directory only).
    Any,
}

fn open_checked(path: &Path, owner: Owner) -> io::Result<File> {
    // NONBLOCK also prevents a substituted FIFO from blocking before fstat.
    let file = File::from(open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    let metadata = file.metadata()?;
    #[cfg(unix)]
    let accepted = {
        use std::os::unix::fs::MetadataExt;
        acceptable(
            metadata.is_file(),
            metadata.uid(),
            metadata.nlink(),
            rustix::process::geteuid().as_raw(),
            owner,
        )
    };
    #[cfg(not(unix))]
    let accepted = {
        let _ = owner;
        metadata.is_file()
    };
    if !accepted {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "archive must be an owned regular file",
        ));
    }
    Ok(file)
}

/// The file checks of [`open_checked`], apart from the open itself: a regular file with
/// one link, owned by `euid` unless `owner` is [`Owner::Any`].
pub(crate) fn acceptable(is_file: bool, uid: u32, nlink: u64, euid: u32, owner: Owner) -> bool {
    is_file && nlink == 1 && (owner == Owner::Any || uid == euid)
}

pub fn private_directory(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    let directory = File::from(open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW,
        Mode::empty(),
    )?);
    let metadata = directory.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != rustix::process::geteuid().as_raw()
            || metadata.mode() & 0o7777 != 0o700
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "managed directory must be owned and mode 0700",
            ));
        }
    }
    Ok(())
}

/// Validate and create a cache path inside a managed component root, i.e. below
/// `<...>/components/<id>/`. Returns the canonical component root, which owns
/// the operation lock. Every directory from the component root down is opened
/// without following links and must be owned by us with mode 0700.
pub(crate) fn prepare_cache(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cache must be an absolute managed path",
        ));
    }
    let root = path
        .ancestors()
        .find(|p| {
            p.parent()
                .and_then(Path::file_name)
                .is_some_and(|n| n == "components")
        })
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "cache must be inside a components/<id> tree",
            )
        })?;
    // Only the external parent may contain platform aliases such as /var.
    if let Some(parent) = root.parent() {
        fs::create_dir_all(parent)?;
    }
    private_directory(root)?;
    let mut current = root.to_path_buf();
    for component in path
        .strip_prefix(root)
        .map_err(io::Error::other)?
        .components()
    {
        current.push(component);
        private_directory(&current)?;
    }
    fs::canonicalize(root)
}

#[cfg(test)]
mod owner_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// J-18: only the bundled source accepts another owner; one link and a regular file
    /// are required of both.
    #[test]
    fn only_the_bundled_source_accepts_another_owner() {
        let (me, root) = (501, 0);
        assert!(acceptable(true, me, 1, me, Owner::Kernel));
        assert!(!acceptable(true, root, 1, me, Owner::Kernel));
        assert!(acceptable(true, root, 1, me, Owner::Any));
        assert!(acceptable(true, 502, 1, me, Owner::Any));
        for owner in [Owner::Kernel, Owner::Any] {
            assert!(!acceptable(true, me, 2, me, owner), "{owner:?}");
            assert!(!acceptable(false, me, 1, me, owner), "{owner:?}");
        }
    }

    /// A real file of another owner (root's `/private/etc/hosts` on macOS): the bundled
    /// open takes it, the cache and release open still refuses it.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_cache_open_still_checks_the_owner() {
        use std::os::unix::fs::MetadataExt;
        let path = Path::new("/private/etc/hosts");
        let metadata = fs::symlink_metadata(path).unwrap();
        assert_eq!((metadata.uid(), metadata.nlink()), (0, 1));
        assert_ne!(rustix::process::geteuid().as_raw(), 0);
        let refused = open_regular(path).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::InvalidInput);
        assert!(open_bundled(path).is_ok());
        // A link is still refused by both.
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("hosts");
        std::os::unix::fs::symlink(path, &link).unwrap();
        assert!(open_bundled(&link).is_err());
        assert!(open_regular(&link).is_err());
    }
}
