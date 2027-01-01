//! Domain packages shipped inside the desktop app (`Contents/Resources`):
//! where that directory is, and which package names it ships.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

/// Package name implied by an installer resource directory.
///
/// The desktop's `stage-*-module.sh` scripts copy a package to
/// `<name>-module`; its manifest `name` is `<name>`. A directory that does not
/// end in `-module` is the package name.
pub fn expected_package_name(dir: &Path) -> Option<&str> {
    let name = dir.file_name()?.to_str()?;
    match name.strip_suffix("-module") {
        Some(package) if !package.is_empty() => Some(package),
        _ => Some(name),
    }
}

/// Absolute directory of the app's `Contents/Resources`, recorded by
/// `agent24 service install` into the LaunchAgent. The service-mode copy at
/// `<data dir>/bin/agent24d` is outside the app, so the lookup beside the
/// executable cannot see the domain packages shipped there.
pub const BUNDLED_RESOURCES_ENV: &str = "AGENT24_BUNDLED_RESOURCES";

/// `Contents/Resources` when this daemon runs from the app (`Resources/backend/`).
/// Otherwise the absolute directory named by [`BUNDLED_RESOURCES_ENV`], when
/// that directory exists. `None` when neither does.
pub fn installer_resources_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|path| path.canonicalize().ok());
    installer_resources_from(exe.as_deref(), std::env::var_os(BUNDLED_RESOURCES_ENV))
}

/// Pure form of [`installer_resources_dir`]. An environment value must be an
/// absolute path to a directory that exists. The executable lookup wins when
/// it names a real directory, so a stale snapshot cannot hide the app the
/// process was actually started from.
pub fn installer_resources_from(
    exe: Option<&Path>,
    env: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    if let Some(dir) = exe.and_then(resources_dir_of).filter(|dir| dir.is_dir()) {
        return Some(dir);
    }
    let dir = PathBuf::from(env?);
    (dir.is_absolute() && dir.is_dir()).then_some(dir)
}

/// `Contents/Resources` for an executable already resolved to
/// `Resources/backend/<name>`. Does not consult the environment.
pub fn resources_dir_of(exe: &Path) -> Option<PathBuf> {
    let backend = exe.parent()?;
    if backend.file_name() != Some(std::ffi::OsStr::new("backend")) {
        return None;
    }
    Some(backend.parent()?.to_path_buf())
}

/// Package names shipped in `resources`: an immediate child directory named
/// `<name>` or `<name>-module` whose `domain-os.yml` parses and says `<name>`.
/// Signatures are not checked: a shipped name is first-party whether or not
/// this copy verifies, so a development install may never take it.
pub fn package_names(resources: &Path) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let Ok(dir) = std::fs::read_dir(resources) else {
        return names;
    };
    for ent in dir.flatten() {
        let path = ent.path();
        if !ent.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Some(expected) = expected_package_name(&path) else {
            continue;
        };
        let Ok(yaml) = std::fs::read_to_string(path.join(crate::discovery::MANIFEST_FILE)) else {
            continue;
        };
        if let Ok(manifest) = agent24_domain::DomainOsManifest::from_yaml(&yaml)
            && manifest.name() == expected
        {
            names.insert(expected.to_owned());
        }
    }
    names
}

/// [`package_names`] of [`installer_resources_dir`]; empty outside the app.
pub fn installer_package_names() -> BTreeSet<String> {
    installer_resources_dir()
        .map(|dir| package_names(&dir))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn shipped_names_come_from_matching_manifests() {
        let t = tempfile::tempdir().unwrap();
        let write = |dir: &str, name: &str| {
            let d = t.path().join(dir);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(
                d.join("domain-os.yml"),
                format!(
                    "name: {name}\nversion: \"0.1.0\"\nroute_namespace: /api/v1/{name}\n\
                     event_module: {name}\ndata_dir: ~/.agent24/os/{name}/\n\
                     kernel_capabilities: []\nimpl_kind: out_of_process_provider\n\
                     spawn:\n  command: bin/{name}\n"
                ),
            )
            .unwrap();
        };
        write("sin90-module", "sin90");
        write("cos72", "cos72");
        write("liar-module", "other");
        assert_eq!(
            package_names(t.path()),
            BTreeSet::from(["cos72".to_owned(), "sin90".to_owned()])
        );
    }
}
