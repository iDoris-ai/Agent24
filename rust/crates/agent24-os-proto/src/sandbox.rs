//! Seatbelt profile for one OS module (SBX-1).
//!
//! A pure function of the paths the module is about to be given. The trampoline
//! hands the text to `/usr/bin/sandbox-exec -p`. macOS only applies it; the
//! function itself has no process and no `unsafe`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

mod grants;
pub use grants::{ExecRoot, SandboxGrants, WriteRule};

/// What [`seatbelt_profile`] needs. Every path is canonicalised (`/var` and
/// `/tmp` become `/private/var` and `/private/tmp` on macOS) before it is
/// written into the profile.
#[derive(Debug)]
pub struct SeatbeltInputs<'a> {
    pub package_dir: &'a Path,
    pub data_dir: &'a Path,
    /// Canonical directory selected by the user. Never an executable prefix.
    pub extra_read_dir: Option<&'a Path>,
    pub callback_sock: &'a Path,
    pub program: &'a Path,
    /// Other binaries this process execs by an absolute path baked into
    /// `program` (a test launcher's interpreter). Same prefix rule as
    /// `program`.
    pub also_programs: &'a [&'a Path],
    /// The user's home. Its contents stay unreadable, except a program prefix
    /// that already lives there (a `pyenv` or `fnm` install) and the data
    /// directory when that is under the home.
    pub home_dir: Option<&'a Path>,
    pub exec_roots: &'a [ExecRoot],
    pub mach_groups: &'a [String],
    pub write_rules: &'a [WriteRule],
}

/// The profile could not be built. Starting the module anyway would run it
/// with no isolation, so the caller refuses.
#[derive(Debug)]
pub struct ProfileError(pub String);

impl std::fmt::Display for ProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Read roots that are not the module's own trees. `/opt/homebrew` and
/// `/usr/local` are where a PATH interpreter keeps its libraries.
const SYSTEM_READ: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/System",
    "/Library",
    "/private/etc",
    // `/etc/localtime` links here; without it the module sees no local zone
    // (UTC, no IANA name) and every "local day" or "Sunday 18:00" is off.
    "/private/var/db/timezone",
    "/dev",
    "/opt/homebrew",
    "/usr/local",
];

/// Devices a runtime writes without them being the module's data.
const WRITE_DEVICES: &[&str] = &["/dev/null", "/dev/zero", "/dev/dtracehelper"];

/// The seatbelt profile for one module.
///
/// # Errors
///
/// [`ProfileError`] when a path cannot be canonicalised or contains a
/// character the profile syntax cannot quote.
pub fn seatbelt_profile(inputs: &SeatbeltInputs<'_>) -> Result<String, ProfileError> {
    let package = canonical(inputs.package_dir)?;
    let data = canonical(inputs.data_dir)?;
    let callback = canonical(inputs.callback_sock)?;
    let home = inputs
        .home_dir
        .map(canonical)
        .transpose()?
        .filter(|p| p != Path::new("/"));

    let mut reads = Vec::new();
    for root in SYSTEM_READ {
        push_unique(&mut reads, PathBuf::from(root));
    }
    // `/usr/bin/python3` on macOS is a stub that reads this symlink and then
    // the toolchain it names. Absent on machines without developer tools.
    for tools in developer_tools() {
        push_unique(&mut reads, tools);
    }
    push_unique(&mut reads, package.clone());
    push_unique(&mut reads, data.clone());
    for path in std::iter::once(inputs.program).chain(inputs.also_programs.iter().copied()) {
        add_program(&mut reads, path, home.as_deref())?;
    }

    let data_dir = data.clone();
    // The module's scratch directory is `<data>/tmp`, already inside this
    // write root. The user temp directory is not a root: every module would
    // otherwise share it with the rest of the user (SBX-1b).
    let mut writes = vec![data];
    for dev in WRITE_DEVICES {
        push_unique(&mut writes, PathBuf::from(*dev));
    }

    let mut callbacks = vec![callback];
    if let Some(raw) = absolute(inputs.callback_sock) {
        push_unique(&mut callbacks, raw);
    }

    let extra = extra_read_filter(inputs.extra_read_dir, &data_dir)?;
    let mut profile = String::from(
        "(version 1)\n\
         (deny default)\n\
         (allow process-fork)\n\
         (allow signal (target same-sandbox))\n\
         (allow sysctl-read)\n\
         (allow file-ioctl)\n\
         (allow file-read-metadata\n    (subpath \"/\")\n",
    );
    profile.push_str(&extra);
    profile.push_str(")\n(allow file-read*\n    (literal \"/\")\n");
    profile.push_str(&extra);
    for path in &reads {
        profile.push_str("    (subpath ");
        profile.push_str(&quote(path)?);
        profile.push_str(")\n");
    }
    profile.push_str(")\n(allow file-map-executable\n");
    for path in &reads {
        profile.push_str("    (subpath ");
        profile.push_str(&quote(path)?);
        profile.push_str(")\n");
    }
    profile.push_str(")\n(allow file-write*\n");
    for path in &writes {
        let filter = if WRITE_DEVICES.contains(&path.to_str().unwrap_or("")) {
            "literal"
        } else {
            "subpath"
        };
        profile.push_str("    (");
        profile.push_str(filter);
        profile.push(' ');
        profile.push_str(&quote(path)?);
        profile.push_str(")\n");
    }
    // Writes inside the data directory stay allowed; the directory node itself
    // cannot be renamed, removed or replaced (#1863 B2). Later rules win.
    profile.push_str(")\n(deny file-write*\n    (literal ");
    profile.push_str(&quote(&data_dir)?);
    profile.push_str(")\n");
    profile.push_str(")\n(allow process-exec\n");
    profile.push_str(&format!("    (subpath {})\n", quote(&package)?));
    for path in std::iter::once(inputs.program).chain(inputs.also_programs.iter().copied()) {
        profile.push_str(&format!("    (literal {})\n", quote(&canonical(path)?)?));
    }
    for root in inputs.exec_roots {
        // Anchor the validated segments without following a module-created
        // symlink. The desktop may install an engine after the module starts.
        let path = if let Ok(relative) = root.path.strip_prefix("data") {
            data_dir.join(relative)
        } else if let Ok(relative) = root.path.strip_prefix("package") {
            package.join(relative)
        } else {
            root.path.clone()
        };
        let kind = if root.directory { "subpath" } else { "literal" };
        profile.push_str(&format!("    ({kind} {})\n", quote(&path)?));
    }
    profile.push_str(")\n");
    // Pin each ancestor so a rename cannot move a read-only tree outside its
    // protected path. Literal filters leave sibling work directories writable.
    let mut pinned = BTreeSet::new();
    for rule in inputs.write_rules {
        if let WriteRule::ReadOnlyData(dir) = rule {
            for parent in dir.ancestors().skip(1) {
                if !parent.as_os_str().is_empty() && pinned.insert(parent) {
                    profile.push_str(&format!(
                        "(deny file-write* (literal {}))\n",
                        quote(&data_dir.join(parent))?
                    ));
                }
            }
            profile.push_str(&format!(
                "(deny file-write* (subpath {}))\n",
                quote(&data_dir.join(dir))?
            ));
        }
    }
    let groups = grants::Groups::load()?;
    let mut services = BTreeSet::new();
    for name in std::iter::once("base").chain(inputs.mach_groups.iter().map(String::as_str)) {
        services.extend(groups.services(name)?);
    }
    profile.push_str("(allow mach-lookup\n");
    for service in services {
        let (filter, name) = match service.strip_suffix('*') {
            Some(prefix) => ("global-name-prefix", prefix),
            None => ("global-name", service.as_str()),
        };
        profile.push_str(&format!("    ({filter} \"{name}\")\n"));
    }
    // D1 (documents' Office → PDF): LibreOffice's single-instance pipe is a
    // socket it can only create at `/tmp/OSL_PIPE_*`, or `/var/tmp/OSL_PIPE_*`
    // when `/tmp` is not writable (osl `pipe.cxx`, hard-coded); without it
    // `soffice --convert-to` exits 1. Only for the module that runs it, only
    // that name, and the directory node (its writability is checked first),
    // never anything else in it.
    if inputs.write_rules.contains(&WriteRule::OfficePipe) {
        profile.push_str(
            ")\n(allow file-write*\n    (literal \"/private/var/tmp\")\n    (regex #\"^/private/var/tmp/OSL_PIPE_[0-9]+_SingleOfficeIPC_[0-9a-fA-F]+$\")\n",
        );
    }
    profile.push_str(
        ")\n\
         (allow network-inbound\n    (local unix-socket)\n)\n\
         (allow network-bind\n    (local unix-socket)\n)\n\
         (allow network-outbound\n",
    );
    for path in &callbacks {
        profile.push_str("    (remote unix-socket (path-literal ");
        profile.push_str(&quote(path)?);
        profile.push_str("))\n");
    }
    profile.push_str(")\n");
    Ok(profile)
}

fn extra_read_filter(dir: Option<&Path>, data: &Path) -> Result<String, ProfileError> {
    // A removable volume can be absent at launch. Do not follow a replacement
    // symlink or prevent the rest of the module from starting.
    let Some(dir) = dir.filter(|p| {
        p.parent().is_some() && p.is_dir() && p.canonicalize().is_ok_and(|path| path == *p)
    }) else {
        return Ok(String::new());
    };
    let rule = format!("(subpath {})", quote(dir)?);
    // Selecting an ancestor (e.g. the home) must not implicitly grant the
    // daemon's state. The package and data retain their own independent rules.
    if let Some(root) = data.parent() {
        let state = module_state_dir(root);
        if state.starts_with(dir) {
            return Ok(format!(
                "    (require-all {rule} (require-not (subpath {})))\n",
                quote(state)?
            ));
        }
    }
    Ok(format!("    {rule}\n"))
}

/// Persistent modules use <state>/os/<name>. An ephemeral daemon instead
/// mounts <name> directly under its private temporary root.
#[must_use]
pub fn module_state_dir(root: &Path) -> &Path {
    if root.ends_with("os") {
        root.parent().unwrap_or(root)
    } else {
        root
    }
}

/// Refuse a data directory the module could have redirected (#1863 B2). The
/// module can write its data directory, including replacing the directory
/// itself with a symlink between two runs; the next profile would then follow
/// that link and grant writes wherever it points. Checked on every start,
/// right before the profile is built: the leaf must be a real directory, and
/// its canonical path must not be `/`, the home, or an ancestor of the home.
/// Returns that canonical path, for the profile to use as is. The profile also
/// denies writes to the directory node itself, so a module (or a process left
/// from an earlier run) cannot rename or replace it at all.
pub fn check_data_dir(data_dir: &Path, home: Option<&Path>) -> Result<PathBuf, ProfileError> {
    let meta = std::fs::symlink_metadata(data_dir).map_err(|e| {
        ProfileError(format!(
            "cannot inspect the data directory {}: {e}",
            data_dir.display()
        ))
    })?;
    if !meta.file_type().is_dir() {
        return Err(ProfileError(format!(
            "the data directory {} is not a plain directory (a symlink?)",
            data_dir.display()
        )));
    }
    let data = canonical(data_dir)?;
    let home = home.map(canonical).transpose()?;
    if data == Path::new("/") || home.is_some_and(|home| home.starts_with(&data)) {
        return Err(ProfileError(format!(
            "the data directory {} resolves to {}, which would expose the home",
            data_dir.display(),
            data.display()
        )));
    }
    Ok(data)
}

/// `<data_dir>/tmp`, cleared on every start, then handed to the module as
/// `TMPDIR`, `TMP` and `TEMP`.
///
/// The leaf is inspected with `symlink_metadata` before anything is removed.
/// A symlink (or anything that is not a plain directory) is unlinked, never
/// followed, and a fresh directory made in its place. Only entries inside a
/// real directory are removed. The returned path is canonical and ends with `/`,
/// which is how macOS spells `TMPDIR`.
///
/// # Errors
///
/// [`ProfileError`] when the leaf cannot be inspected, removed, created,
/// cleared or canonicalised.
pub fn reset_module_temp(data_dir: &Path) -> Result<PathBuf, ProfileError> {
    let temp = data_dir.join("tmp");
    match std::fs::symlink_metadata(&temp) {
        Ok(meta) if meta.file_type().is_dir() => clear_dir_contents(&temp)?,
        Ok(_) => {
            // A symlink or file left by the module itself: unlink the leaf (a
            // symlink is not followed) and start over, so a module cannot
            // switch off its own restarts.
            std::fs::remove_file(&temp).map_err(|error| {
                ProfileError(format!(
                    "could not remove the odd module temp entry {}: {error}",
                    temp.display()
                ))
            })?;
            create_temp(&temp)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => create_temp(&temp)?,
        Err(error) => {
            return Err(ProfileError(format!(
                "could not inspect the module temp directory {}: {error}",
                temp.display()
            )));
        }
    }
    let mut canon = canonical(&temp)?.into_os_string();
    canon.push("/");
    Ok(PathBuf::from(canon))
}

fn create_temp(temp: &Path) -> Result<(), ProfileError> {
    std::fs::create_dir(temp).map_err(|error| {
        ProfileError(format!(
            "could not create the module temp directory {}: {error}",
            temp.display()
        ))
    })
}

/// Remove entries in `dir` and nothing outside it. A symlink entry is unlinked,
/// not followed. The module may have left read-only directories (a Go module
/// cache is 0555 holding 0444 files), so each real directory is given owner
/// rwx before it is read; the daemon owns these files. `chflags uchg` is left
/// to an operator.
fn clear_dir_contents(dir: &Path) -> Result<(), ProfileError> {
    let fail = |what: &Path, error: std::io::Error| {
        ProfileError(format!(
            "could not clear {} in the module temp directory: {error}",
            what.display()
        ))
    };
    owner_rwx(dir).map_err(|error| fail(dir, error))?;
    for entry in std::fs::read_dir(dir).map_err(|error| fail(dir, error))? {
        let entry = entry.map_err(|error| fail(dir, error))?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|error| fail(&path, error))?;
        if kind.is_dir() {
            // `remove_dir_all` clears any depth; the chmod walk is only for
            // the read-only trees it cannot remove.
            if std::fs::remove_dir_all(&path).is_err() {
                clear_dir_contents(&path)?;
                std::fs::remove_dir(&path).map_err(|error| fail(&path, error))?;
            }
        } else {
            std::fs::remove_file(&path).map_err(|error| fail(&path, error))?;
        }
    }
    Ok(())
}

fn owner_rwx(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.file_type().is_dir() {
        // Swapped for a symlink after the type check: chmod would follow it.
        return Err(std::io::Error::other("not a directory"));
    }
    let mode = meta.permissions().mode();
    if mode & 0o700 == 0o700 {
        return Ok(());
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode | 0o700))
}

/// Canonicalise `path`, keeping a trailing component that does not exist yet
/// (the data directory, or the socket, created around spawn).
pub fn canonical(path: &Path) -> Result<PathBuf, ProfileError> {
    let mut rest = Vec::new();
    let mut cur = path.to_path_buf();
    loop {
        if let Ok(found) = cur.canonicalize() {
            let mut out = found;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return Ok(out);
        }
        let Some(name) = cur.file_name().map(std::ffi::OsStr::to_os_string) else {
            return Err(ProfileError(format!(
                "could not canonicalise {}",
                path.display()
            )));
        };
        rest.push(name);
        if !cur.pop() {
            return Err(ProfileError(format!(
                "could not canonicalise {}",
                path.display()
            )));
        }
    }
}

/// Read prefixes for one program: its canonical path, and the path it was
/// given when that is a different absolute spelling (a symlink). Seatbelt
/// checks the path handed to `exec`, not only the vnode it resolves to.
fn add_program(
    reads: &mut Vec<PathBuf>,
    path: &Path,
    home: Option<&Path>,
) -> Result<(), ProfileError> {
    let program = canonical(path)?;
    for dir in program_prefixes(&program, home) {
        push_unique(reads, dir);
    }
    if let Some(raw) = absolute(path)
        && raw != program
    {
        for dir in program_prefixes(&raw, home) {
            push_unique(reads, dir);
        }
    }
    Ok(())
}

/// Parent and grandparent of `program`, so a binary can read the libraries
/// next to it (`bin/` + `lib/` under one prefix). Never `/` and never the
/// home directory itself — that would make the rest of the home readable.
fn program_prefixes(program: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Some(parent) = program.parent() else {
        return out;
    };
    push_prefix(&mut out, parent, home);
    if let Some(grand) = parent.parent() {
        push_prefix(&mut out, grand, home);
    }
    out
}

fn push_prefix(out: &mut Vec<PathBuf>, dir: &Path, home: Option<&Path>) {
    if dir.as_os_str().is_empty() || dir == Path::new("/") {
        return;
    }
    if home.is_some_and(|home| dir == home) {
        return;
    }
    push_unique(out, dir.to_path_buf());
}

fn push_unique(out: &mut Vec<PathBuf>, path: PathBuf) {
    if path.as_os_str().is_empty() || out.iter().any(|have| have == &path) {
        return;
    }
    out.push(path);
}

fn absolute(path: &Path) -> Option<PathBuf> {
    path.is_absolute().then(|| path.to_path_buf())
}

/// The macOS `/usr/bin/python3` stub reads `/var/select/developer_dir` and then
/// the toolchain that link names. Nothing is added when the link is absent.
fn developer_tools() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(dir) = canonical(Path::new("/var/select")) {
        out.push(dir);
    }
    if let Ok(target) = canonical(Path::new("/var/select/developer_dir"))
        && !target.starts_with("/usr")
        && !target.starts_with("/Library")
        && !target.starts_with("/System")
    {
        out.push(target);
    }
    out
}

fn quote(path: &Path) -> Result<String, ProfileError> {
    let text = path.to_str().ok_or_else(|| {
        ProfileError(format!(
            "path {} is not valid UTF-8, so it cannot go in a seatbelt profile",
            path.display()
        ))
    })?;
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '\\' | '"' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => {
                return Err(ProfileError(format!(
                    "path {text} contains a control character, so it cannot go in a seatbelt profile"
                )));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn inputs<'a>(
        package: &'a Path,
        data: &'a Path,
        callback: &'a Path,
        program: &'a Path,
        home: Option<&'a Path>,
    ) -> SeatbeltInputs<'a> {
        SeatbeltInputs {
            package_dir: package,
            data_dir: data,
            extra_read_dir: None,
            callback_sock: callback,
            program,
            also_programs: &[],
            home_dir: home,
            exec_roots: &[],
            mach_groups: &[],
            write_rules: &[],
        }
    }

    fn grants(entries: &[&str]) -> SandboxGrants {
        serde_json::from_value(serde_json::json!(entries)).unwrap()
    }

    fn profile(root: &Path, grants: &SandboxGrants) -> String {
        let package = root.join("pkg");
        let data = root.join("data");
        let callback = root.join("cb.sock");
        let mut spec = inputs(&package, &data, &callback, Path::new("/usr/bin/tee"), None);
        spec.exec_roots = &grants.exec_roots;
        spec.mach_groups = &grants.mach_groups;
        spec.write_rules = &grants.write_rules;
        seatbelt_profile(&spec).unwrap()
    }

    #[test]
    fn data_exec_requires_a_covering_readonly_directory() {
        for entries in [
            vec!["exec:data/bin/tool"],
            vec!["readonly:data/bin/", "exec:data/bin2/tool"],
            vec!["exec:data/bin/", "readonly:data/bin/sub/"],
        ] {
            let err = serde_json::from_value::<SandboxGrants>(serde_json::json!(entries))
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("exec:data/") && err.contains("readonly:data/"),
                "{err}"
            );
        }
        for invalid in [
            "readonly:data/",
            "readonly:data/bin",
            "readonly:data//bin/",
            "readonly:data/bin/../",
            "readonly:package/bin/",
        ] {
            assert!(serde_json::from_value::<SandboxGrants>(serde_json::json!([invalid])).is_err());
        }
    }

    #[test]
    fn merging_reviewed_declarations_keeps_each_grant_once() {
        let mut catalog = grants(&[
            "mach:frameworks",
            "exec:data/bin/",
            "readonly:data/bin/",
            "office_pipe",
        ]);
        let list = grants(&[
            "mach:frameworks",
            "mach:audio",
            "exec:data/bin/",
            "readonly:data/bin/",
            "exec-system:os-version",
            "office_pipe",
        ]);
        catalog.union_with(&list);
        assert_eq!(catalog, list);
    }

    #[test]
    fn audio_player_needs_only_base_frameworks_and_audio() {
        let t = tempfile::tempdir().unwrap();
        let text = profile(t.path(), &grants(&["mach:frameworks", "mach:audio"]));
        assert_eq!(text.matches("(global-name ").count(), 14);
        assert!(text.contains("com.apple.audio.AudioSession"));
        assert!(text.contains("com.apple.cfprefsd.agent"));
        assert!(!text.contains("com.apple.fonts"));
        assert!(!text.contains("com.apple.pasteboard.1"));
        assert!(!text.contains("OSL_PIPE"));
        assert!(!text.contains("/usr/bin/sw_vers"));
    }

    #[test]
    fn catalog_exec_filters_protect_both_pinned_engines_after_data_write() {
        let t = tempfile::tempdir().unwrap();
        let root = canonical(t.path()).unwrap();
        let catalog: serde_json::Value = serde_json::from_str(include_str!(
            "../../../apps/agent24-documents/component.json"
        ))
        .unwrap();
        let grants = serde_json::from_value(catalog["sandbox"].clone()).unwrap();
        let text = profile(&root, &grants);
        let exec = text.split_once("(allow process-exec\n").unwrap().1;
        let exec = exec.split_once("\n)").unwrap().0;
        assert!(exec.contains(&format!("(subpath \"{}/pkg/bin\")", root.display())));
        assert!(exec.contains("(literal \"/usr/bin/sw_vers\")"));
        let writes = text.split_once("(allow file-write*").unwrap().1;
        for parent in ["engines", "engines/libreoffice", "engines/pdf2docx"] {
            let path = root.join("data").join(parent);
            let rule = format!("(deny file-write* (literal {}))", quote(&path).unwrap());
            assert_eq!(writes.matches(&rule).count(), 1, "{rule}");
        }
        for (version, program) in [
            (
                "libreoffice/26.8.3",
                "LibreOffice.app/Contents/MacOS/soffice",
            ),
            ("pdf2docx/0.5.13-a24.2", "a24-pdf2docx/a24-pdf2docx"),
        ] {
            let dir = format!("{}/data/engines/{version}", root.display());
            assert!(exec.contains(&format!("(literal \"{dir}/{program}\")")));
            assert!(writes.contains(&format!("(deny file-write* (subpath \"{dir}\"))")));
        }
        assert_eq!(text.matches("(global-name ").count(), 23);
        for service in [
            "com.apple.analyticsd",
            "com.apple.fonts",
            "com.apple.cvmsServ",
        ] {
            assert!(text.contains(service));
        }
        assert!(text.contains("com.apple.distributed_notifications@"));
        assert!(!text.contains("com.apple.audio.AudioSession"));
        assert!(text.contains("OSL_PIPE"));
    }

    #[cfg(target_os = "macos")]
    fn build_test_engine(root: &Path, engine: &Path) {
        let source = root.join("engine.c");
        std::fs::write(
            &source,
            "#include <stdio.h>\nint main(void) { puts(\"ok\"); }",
        )
        .unwrap();
        assert!(
            std::process::Command::new("cc")
                .arg(source)
                .arg("-o")
                .arg(engine)
                .status()
                .unwrap()
                .success()
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn seatbelt_pins_readonly_engine_ancestors() {
        let t = tempfile::tempdir().unwrap();
        let root = canonical(t.path()).unwrap();
        let (package, data) = (root.join("pkg"), root.join("data"));
        std::fs::create_dir(&package).unwrap();
        std::fs::create_dir_all(data.join("ordinary")).unwrap();
        let callback = root.join("cb.sock");
        let sh = Path::new("/bin/bash");
        let mut spec = inputs(&package, &data, &callback, sh, None);
        let grants = grants(&[
            "exec:data/engines/x/1.0/tool",
            "readonly:data/engines/x/1.0/",
            "readonly:data/engines/y/1.0/",
        ]);
        spec.exec_roots = &grants.exec_roots;
        spec.write_rules = &grants.write_rules;
        let helpers = [
            Path::new("/bin/mv"),
            Path::new("/bin/ln"),
            Path::new("/bin/mkdir"),
        ];
        spec.also_programs = &helpers;
        let profile = seatbelt_profile(&spec).unwrap();
        let run = |script: &str| {
            std::process::Command::new("/usr/bin/sandbox-exec")
                .args(["-p", &profile])
                .arg(sh)
                .args(["-c", script])
                .current_dir(&data)
                .output()
                .unwrap()
        };
        let ordinary = run(
            "echo ok > ordinary/file && /bin/mv ordinary moved && /bin/ln -s moved link \
             && /bin/ln moved/file ordinary-link",
        );
        assert!(ordinary.status.success(), "{ordinary:?}");
        assert_eq!(std::fs::read(data.join("moved/file")).unwrap(), b"ok\n");

        // The host can install the engine after the module starts.
        let version = data.join("engines/x/1.0");
        std::fs::create_dir_all(&version).unwrap();
        build_test_engine(&root, &version.join("tool"));
        eprintln!("mkdir engines/other: {:?}", run("/bin/mkdir engines/other"));
        let work = run("/bin/mkdir engines/x/work && echo ok > engines/x/work/file");
        assert!(work.status.success(), "{work:?}");
        let inner = run("/bin/mv engines/x engines/x.old");
        let outer = run("/bin/mv engines engines.old");
        assert!(
            !inner.status.success() && !outer.status.success(),
            "{inner:?} {outer:?}"
        );
        let symlink = run("/bin/ln -s ../moved engines/y");
        let hardlink = run("/bin/ln engines/x/1.0/tool alias && echo changed > alias");
        eprintln!("{inner:?} {outer:?} {symlink:?} {hardlink:?}");
        assert!(!symlink.status.success());
        assert!(!hardlink.status.success());
        let original = run("exec engines/x/1.0/tool");
        assert!(original.status.success(), "{original:?}");
        assert_eq!(original.stdout, b"ok\n");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn seatbelt_blocks_shell_and_writes_but_runs_declared_engine() {
        let t = tempfile::tempdir().unwrap();
        let root = canonical(t.path()).unwrap();
        std::fs::create_dir(root.join("pkg")).unwrap();
        let libs = root.join("data/engine/lib");
        std::fs::create_dir_all(&libs).unwrap();
        std::fs::write(libs.join("existing"), b"original").unwrap();
        let engine = root.join("data/engine/tool");
        build_test_engine(&root, &engine);
        let run = |profile: &str, program: &Path, args: &[&str]| {
            std::process::Command::new("/usr/bin/sandbox-exec")
                .args(["-p", profile])
                .arg(program)
                .args(args)
                .current_dir(root.join("data"))
                .output()
                .unwrap()
        };
        let default = profile(&root, &SandboxGrants::default());
        let tee = Path::new("/usr/bin/tee");
        assert!(run(&default, tee, &["ordinary"]).status.success());
        assert!(
            !run(&default, Path::new("/bin/sh"), &["-c", "exit 0"])
                .status
                .success()
        );
        assert!(!run(&default, &engine, &[]).status.success());
        let declared = profile(
            &root,
            &grants(&[
                "exec:data/engine/tool",
                "readonly:data/engine/",
                "mach:graphics",
            ]),
        );
        let ok = run(&declared, &engine, &[]);
        assert!(ok.status.success(), "{ok:?}");
        assert_eq!(ok.stdout, b"ok\n");
        assert!(run(&declared, tee, &["other"]).status.success());
        assert!(root.join("data/other").is_file());
        assert!(!run(&declared, tee, &["engine/lib/new"]).status.success());
        assert!(!libs.join("new").exists());
        assert!(
            !run(&declared, tee, &["engine/lib/existing"])
                .status
                .success()
        );
        assert_eq!(std::fs::read(libs.join("existing")).unwrap(), b"original");
        assert!(!run(&declared, tee, &["engine/tool"]).status.success());
        assert!(run(&declared, &engine, &[]).status.success());
    }

    #[test]
    fn default_exec_and_mach_are_limited_to_package_program_and_base() {
        let t = tempfile::tempdir().unwrap();
        let root = canonical(t.path()).unwrap();
        let profile = seatbelt_profile(&inputs(
            &root.join("pkg"),
            &root.join("data"),
            &root.join("cb.sock"),
            Path::new("/bin/echo"),
            None,
        ))
        .unwrap();
        assert!(!profile.contains("(allow process-exec)"));
        assert!(!profile.contains("(allow mach-lookup)"));
        let exec = profile.split_once("(allow process-exec\n").unwrap().1;
        let exec = exec.split_once("\n)").unwrap().0;
        assert!(exec.contains(&format!("(subpath \"{}/pkg\")", root.display())));
        // `/bin` is a symlink to `/usr/bin` on Linux. The profile carries the resolved path.
        let echo = canonical(Path::new("/bin/echo")).unwrap();
        assert!(exec.contains(&format!("(literal \"{}\")", echo.display())));
        assert!(!exec.contains("(subpath \"/bin\")"));
        assert_eq!(profile.matches("(global-name ").count(), 4);
        assert!(profile.contains("com.apple.logd"));
    }

    #[test]
    fn extra_read_dir_never_grants_writes_or_executable_mappings() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let music = root.join("Music");
        std::fs::create_dir(&music).unwrap();
        let callback = root.join("cb.sock");
        let package = root.join("pkg");
        let data = root.join("data");
        let mut spec = inputs(&package, &data, &callback, Path::new("/bin/sh"), None);
        let rule = format!("(subpath {})", quote(&music).unwrap());
        assert!(!seatbelt_profile(&spec).unwrap().contains(&rule));
        spec.extra_read_dir = Some(&music);
        let profile = seatbelt_profile(&spec).unwrap();
        let section = |op: &str| {
            profile
                .split_once(&format!("(allow {op}\n"))
                .unwrap()
                .1
                .split_once("\n)")
                .unwrap()
                .0
        };
        assert!(section("file-read*").contains(&rule));
        assert!(section("file-read-metadata").contains(&rule));
        assert!(!section("file-write*").contains(&rule));
        assert!(!section("file-map-executable").contains(&rule));
    }

    #[test]
    fn extra_read_dir_excludes_daemon_state_when_selecting_its_parent() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        let state = home.join("state");
        let rule = extra_read_filter(Some(&home), &state.join("os/remote")).unwrap();
        assert!(rule.contains(&format!(
            "(require-not (subpath {}))",
            quote(&state).unwrap()
        )));
    }

    /// D1: only a profile asked for it lets LibreOffice create its pipe, and
    /// then only `/var/tmp/OSL_PIPE_*`.
    #[test]
    fn the_office_pipe_rule_is_only_for_the_module_that_asks() {
        let t = tempfile::tempdir().unwrap();
        let root = canonical(t.path()).unwrap();
        let (package, data) = (root.join("pkg"), root.join("data"));
        std::fs::create_dir_all(&package).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let sh = Path::new("/bin/sh");
        let callback = root.join("cb.sock");
        let mut asked = inputs(&package, &data, &callback, sh, None);
        assert!(!seatbelt_profile(&asked).unwrap().contains("OSL_PIPE"));
        asked.write_rules = &[WriteRule::OfficePipe];
        let profile = seatbelt_profile(&asked).unwrap();
        assert!(
            profile.contains(
                "(regex #\"^/private/var/tmp/OSL_PIPE_[0-9]+_SingleOfficeIPC_[0-9a-fA-F]+$\")"
            ),
            "{profile}"
        );
        assert!(
            !profile.contains("(subpath \"/private/var/tmp\")"),
            "{profile}"
        );
    }

    /// #1863 B2: under the generated profile the module writes inside its
    /// data directory but cannot move the directory itself out of the way.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_data_dir_itself_cannot_be_moved_under_the_profile() {
        let t = tempfile::tempdir().unwrap();
        let root = canonical(t.path()).unwrap();
        let package = root.join("pkg");
        let data = root.join("data");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let sh = Path::new("/bin/bash");
        let callback = root.join("cb.sock");
        let mut spec = inputs(&package, &data, &callback, sh, None);
        let helpers = &[Path::new("/bin/rm"), Path::new("/bin/mv")];
        spec.also_programs = helpers;
        let profile = seatbelt_profile(&spec).unwrap();
        let run = |script: &str| {
            std::process::Command::new("/usr/bin/sandbox-exec")
                .arg("-p")
                .arg(&profile)
                .arg(sh)
                .arg("-c")
                .arg(script)
                .current_dir(&data)
                .status()
                .unwrap()
                .success()
        };
        let d = data.display();
        assert!(run(&format!("echo x > '{d}/f' && rm '{d}/f'")));
        assert!(!run(&format!("/bin/mv '{d}' '{d}.old'")));
        assert!(data.is_dir() && !root.join("data.old").exists());
    }

    /// A module reads the local time zone: `/etc/localtime` resolves into
    /// `/var/db/timezone`, which must be readable under the profile.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_local_time_zone_is_readable_under_the_profile() {
        let t = tempfile::tempdir().unwrap();
        let root = canonical(t.path()).unwrap();
        let package = root.join("pkg");
        let data = root.join("data");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let sh = Path::new("/bin/bash");
        let callback = root.join("cb.sock");
        let mut spec = inputs(&package, &data, &callback, sh, None);
        let helpers = &[Path::new("/bin/cat")];
        spec.also_programs = helpers;
        let profile = seatbelt_profile(&spec).unwrap();
        let ok = std::process::Command::new("/usr/bin/sandbox-exec")
            .arg("-p")
            .arg(&profile)
            .arg(sh)
            .arg("-c")
            .arg("/bin/cat /etc/localtime > /dev/null")
            .current_dir(&data)
            .status()
            .unwrap()
            .success();
        assert!(ok, "the zone file behind /etc/localtime must be readable");
    }

    #[test]
    fn a_data_dir_swapped_for_a_symlink_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let data = t.path().join("data");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        check_data_dir(&data, Some(&home)).unwrap();

        std::fs::remove_dir(&data).unwrap();
        std::os::unix::fs::symlink(&home, &data).unwrap();
        let err = check_data_dir(&data, Some(&home)).unwrap_err();
        assert!(err.0.contains("not a plain directory"), "{err}");

        let err = check_data_dir(&home, Some(&home)).unwrap_err();
        assert!(err.0.contains("expose the home"), "{err}");
        let err = check_data_dir(t.path(), Some(&home)).unwrap_err();
        assert!(err.0.contains("expose the home"), "{err}");
    }

    #[test]
    fn a_quote_and_a_backslash_in_a_path_are_escaped() {
        let root = tempfile::tempdir().unwrap();
        let package = root.path().join("pkg");
        let data = root.path().join("a\"b\\c");
        let temp = root.path().join("tmp");
        std::fs::create_dir(&package).unwrap();
        std::fs::create_dir(&data).unwrap();
        std::fs::create_dir(&temp).unwrap();
        let callback = temp.join("cb.sock");
        let profile = seatbelt_profile(&inputs(
            &package,
            &data,
            &callback,
            Path::new("/bin/sh"),
            None,
        ))
        .unwrap();
        assert!(
            profile.contains(r#"(subpath "/"#) && profile.contains(r#"a\"b\\c")"#),
            "{profile}"
        );
        assert!(!profile.contains("a\"b\\c\")"), "{profile}");
    }

    #[test]
    fn var_and_tmp_are_canonicalised_and_the_home_is_not_readable() {
        let root = tempfile::tempdir().unwrap();
        let package = root.path().join("pkg");
        let data = root.path().join("data");
        std::fs::create_dir(&package).unwrap();
        // Data is named but not created: canonicalise keeps the missing leaf.
        let user_temp = std::env::temp_dir();
        let callback = user_temp.join(format!("a24-sbx-{}.sock", std::process::id()));
        let home = PathBuf::from("/Users/sbx-home-not-real");
        let profile = seatbelt_profile(&inputs(
            &package,
            &data,
            &callback,
            Path::new("/bin/sh"),
            Some(&home),
        ))
        .unwrap();
        // The user temp directory is not a read or write root. The closing
        // quote keeps a longer data path that merely lives under it (this
        // test's tempdir does) from matching.
        let canon_temp = canonical(&user_temp).unwrap();
        let as_subpath = format!("(subpath \"{}\")", canon_temp.display());
        let as_literal = format!("(literal \"{}\")", canon_temp.display());
        assert!(!profile.contains(&as_subpath), "{profile}");
        assert!(!profile.contains(&as_literal), "{profile}");
        if canon_temp.starts_with("/private/") {
            let raw = format!("(subpath \"{}\")", user_temp.display());
            assert!(!profile.contains(&raw), "{profile}");
        }
        let canon_data = canonical(&data).unwrap();
        assert!(profile.contains(&format!("(subpath \"{}\")", canon_data.display())));
        assert!(
            !profile.contains("(subpath \"/Users/sbx-home-not-real\")"),
            "{profile}"
        );
        assert!(profile.contains("(deny default)"));
        assert!(profile.contains("(literal \"/\")"));
        assert!(profile.contains("(allow network-outbound"));
        assert!(!profile.contains("network-outbound\n    (remote ip"));
        assert!(profile.contains("(literal \"/dev/null\")"));
        // The package is readable and not a write root of its own when the
        // data directory is a sibling.
        let canon_pkg = canonical(&package).unwrap();
        assert!(profile.contains(&format!("(subpath \"{}\")", canon_pkg.display())));
        let write = profile.split("(allow file-write*").nth(1).unwrap();
        let write = write.split("\n)").next().unwrap();
        assert!(
            !write.contains(&canon_pkg.display().to_string()),
            "package is writable: {write}"
        );
    }

    #[test]
    fn a_program_prefix_under_the_home_is_readable_and_the_home_itself_is_not() {
        let root = tempfile::tempdir().unwrap();
        let package = root.path().join("pkg");
        let data = root.path().join("data");
        let temp = root.path().join("tmp");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&temp).unwrap();
        let home = root.path().join("home");
        let program = home.join("rt/bin/node");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(&program, b"").unwrap();
        let profile = seatbelt_profile(&inputs(
            &package,
            &data,
            &temp.join("cb.sock"),
            &program,
            Some(&home),
        ))
        .unwrap();
        let prefix = canonical(program.parent().unwrap().parent().unwrap()).unwrap();
        assert!(
            profile.contains(&format!("(subpath \"{}\")", prefix.display())),
            "{profile}"
        );
        let home = canonical(&home).unwrap();
        assert!(
            !profile.contains(&format!("(subpath \"{}\")", home.display())),
            "the home itself became readable: {profile}"
        );
    }
}
