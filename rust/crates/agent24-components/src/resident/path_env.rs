//! The `PATH` a resident component is started with (COMPONENT-SPEC-v1 甲.1, 甲.5).
//!
//! The kernel's own `PATH` is passed on, with the directory of the kernel's executable
//! put first: in the release layouts `agent24` sits next to `agent24d`, and a component
//! may run the command line by name. Under launchd the inherited `PATH` is only the
//! system directories.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

/// `inherited` with the directory of `kernel_exe` first and nowhere else. `inherited`
/// unchanged when that directory is unknown or missing, or cannot go into a `PATH`.
pub(super) fn module_path(kernel_exe: &Path, inherited: Option<OsString>) -> Option<OsString> {
    let Some(dir) = kernel_exe
        .parent()
        .filter(|dir| dir.is_absolute() && dir.is_dir())
    else {
        return inherited;
    };
    let rest: Vec<PathBuf> = inherited
        .as_deref()
        .map(|path| std::env::split_paths(path).filter(|p| p != dir).collect())
        .unwrap_or_default();
    std::env::join_paths(std::iter::once(dir.to_path_buf()).chain(rest))
        .ok()
        .or(inherited)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_kernel_directory_goes_first_once_and_the_rest_keeps_its_order() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let exe = bin.join("agent24d");
        let inherited = format!("/usr/bin:{}:/bin", bin.display());
        assert_eq!(
            module_path(&exe, Some(inherited.into())).unwrap(),
            OsString::from(format!("{}:/usr/bin:/bin", bin.display()))
        );
        // No PATH at all: just the directory.
        assert_eq!(module_path(&exe, None).unwrap(), bin.as_os_str());
        // A directory that does not exist, or a relative path, adds nothing.
        let missing = dir.path().join("gone/agent24d");
        assert_eq!(
            module_path(&missing, Some("/usr/bin".into())),
            Some("/usr/bin".into())
        );
        assert_eq!(module_path(Path::new("agent24d"), None), None);
    }
}
