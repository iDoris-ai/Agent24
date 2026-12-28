//! The release builds the archive after compiling agent24d. Its digest, size and
//! exact release tag live in the bundled manifest, sealed by the macOS app signature.
//! On macOS, install and start verify the App bundle signature and Team ID only,
//! without rechecking each Mach-O. Download verifies the archive SHA-256 against
//! the manifest. At start, only four entry files are hashed against the local
//! marker. This detects corruption, but a process running as the same user can
//! change both the files and the marker. The rest of the tree is not rehashed.

use super::{DownloadError, InstallError, ResidentError, ResidentOptions, Run, SigningRequirement};
use crate::integrity::{clean_path, is_sha256_hex, set_unix_mode, sha256_hex};
use flate2::read::GzDecoder;
use rustix::process::{Pid, test_kill_process_group};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{MetadataExt, symlink},
    path::{Component, Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::{Child, Command},
};

const TREES: [&str; 3] = ["app", "open-design", "open-design-web-standalone"];
const ENTRIES: [&str; 4] = [
    "app/prebundled/agent24-headless.cjs",
    "app/prebundled/daemon/daemon-cli.mjs",
    "app/prebundled/daemon/daemon-sidecar.mjs",
    "app/prebundled/web-sidecar.mjs",
];
const REQUIRED: [&str; 6] = [
    "app/package.json",
    "app/prebundled/agent24-headless.mjs",
    ENTRIES[0],
    ENTRIES[1],
    ENTRIES[2],
    ENTRIES[3],
];
const MARKER: &str = ".agent24-component.json";
pub(super) const STOP_GRACE: Duration = Duration::from_secs(15);

#[derive(Deserialize)]
pub(super) struct Lock {
    pub id: String,
    pub version: String,
    pub run: Run,
    sha: String,
    release_prefix: String,
    manifest: String,
    macos_team_id: String,
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Asset {
    version: String,
    od_sha: String,
    platform: String,
    arch: String,
    url: String,
    sha256: String,
    size: u64,
}

impl Asset {
    fn matches(&self, lock: &Lock, platform: &str) -> bool {
        if self.version != lock.version
            || self.od_sha != lock.sha
            || self.size == 0
            || !is_sha256_hex(&self.sha256)
            || format!("{}-{}", self.platform, self.arch) != platform
        {
            return false;
        }
        let filename = format!(
            "open-design-{}-{}-{platform}-{}.tar.gz",
            lock.version,
            &lock.sha[..7],
            &self.sha256[..12]
        );
        self.url
            .strip_prefix(&lock.release_prefix)
            .and_then(|s| s.split_once('/'))
            .is_some_and(|(tag, file)| semver::Version::parse(tag).is_ok() && file == filename)
    }

    async fn download(&self, base: &Path) -> Result<fs::File, DownloadError> {
        let url = self
            .url
            .parse()
            .map_err(|_| DownloadError::Network("invalid locked URL"))?;
        let mut response = tokio::time::timeout(
            Duration::from_secs(30),
            crate::download::open_design_response(url),
        )
        .await
        .map_err(|_| DownloadError::Network("download timeout"))??;
        let mut file = tempfile::tempfile_in(base)?;
        let mut hash = Sha256::new();
        let mut remaining = self.size;
        while let Some(chunk) = tokio::time::timeout(Duration::from_secs(30), response.chunk())
            .await
            .map_err(|_| DownloadError::Network("download timeout"))?
            .map_err(|_| DownloadError::Network("body interrupted"))?
        {
            remaining = remaining
                .checked_sub(chunk.len() as u64)
                .ok_or(DownloadError::TooLarge)?;
            file.write_all(&chunk)?;
            hash.update(chunk);
        }
        if remaining != 0 {
            return Err(DownloadError::Network("wrong size"));
        }
        if format!("{:x}", hash.finalize()) != self.sha256 {
            return Err(DownloadError::HashMismatch);
        }
        io::Seek::rewind(&mut file)?;
        Ok(file)
    }

    fn directory(&self, base: &Path) -> PathBuf {
        base.join(format!(
            "{}-{}-{}",
            &self.od_sha[..7],
            self.platform,
            self.arch
        ))
    }

    fn check(&self, dir: &Path) -> Result<(), InstallError> {
        let marker = read_json(&dir.join(MARKER))?;
        if marker["sha256"] != self.sha256 || !REQUIRED.iter().all(|name| dir.join(name).is_file())
        {
            return Err(invalid("missing or stale Open Design installation"));
        }
        if marker["entrySha256"] != entry_hashes(dir)? {
            return Err(InstallError::HashMismatch("Open Design entry files".into()));
        }
        Ok(())
    }

    fn unpack(&self, base: &Path, file: fs::File) -> Result<(), InstallError> {
        self.unpack_with_rename(base, file, |from, to| fs::rename(from, to))
    }

    fn unpack_with_rename(
        &self,
        base: &Path,
        file: fs::File,
        rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
    ) -> Result<(), InstallError> {
        let stage = tempfile::tempdir_in(base)?;
        let root = stage.path().canonicalize()?;
        let dest = self.directory(base);
        self.extract(&root, file)
            .and_then(|()| {
                if dest.exists() {
                    tree_modes(&dest, false)?;
                    fs::remove_dir_all(&dest)?;
                }
                // macOS 15 requires owner write permission on the source directory.
                rename(&root, &dest)?;
                Ok(())
            })
            .inspect_err(|_| {
                // TempDir cannot remove children of read-only directories.
                let _ = tree_modes(&root, false);
            })?;
        if let Err(error) = tree_modes(&dest, true) {
            let _ = tree_modes(&dest, false);
            let _ = fs::remove_dir_all(&dest);
            return Err(error.into());
        }
        Ok(())
    }

    fn extract(&self, root: &Path, file: fs::File) -> Result<(), InstallError> {
        let mut links = Vec::new();
        let mut archive = tar::Archive::new(GzDecoder::new(file));
        for entry in archive.entries()? {
            let mut entry = entry?;
            let kind = entry.header().entry_type();
            let path = entry.path()?.into_owned();
            clean_path(&path.to_string_lossy(), kind.is_dir())
                .map_err(InstallError::ManifestViolation)?;
            if !TREES.iter().any(|tree| path.starts_with(tree)) {
                return Err(invalid("unexpected resource tree"));
            }
            // Materialize links last so extraction never traverses an archive link.
            if kind.is_symlink() {
                links.push((
                    root.join(path),
                    entry
                        .link_name()?
                        .ok_or_else(|| invalid("missing link target"))?
                        .into_owned(),
                ));
            } else if kind.is_file() || kind.is_dir() {
                entry.unpack_in(root)?;
            } else {
                return Err(invalid("unsupported tar member"));
            }
        }
        for tree in TREES {
            if !root.join(tree).is_dir() {
                return Err(invalid("missing resource tree"));
            }
        }
        for (path, target) in links {
            install_link(root, &path, &target)?;
        }
        if !REQUIRED.iter().all(|name| root.join(name).is_file())
            || read_json(&root.join(REQUIRED[0]))?["version"] != self.version
        {
            return Err(invalid("invalid Open Design package"));
        }
        let marker = json!({"sha256":self.sha256,"entrySha256":entry_hashes(root)?});
        fs::write(root.join(MARKER), marker.to_string())?;
        Ok(())
    }
}

fn invalid(reason: &str) -> InstallError {
    InstallError::ManifestViolation(reason.into())
}

fn read_json(path: &Path) -> Result<Value, InstallError> {
    serde_json::from_slice(&fs::read(path)?).map_err(|_| invalid("invalid Open Design JSON"))
}

fn entry_hashes(dir: &Path) -> io::Result<Value> {
    let mut hashes = json!({});
    for name in ENTRIES {
        hashes[name] = json!(sha256_hex(&fs::read(dir.join(name))?));
    }
    Ok(hashes)
}

fn install_link(root: &Path, path: &Path, target: &Path) -> Result<(), InstallError> {
    let mut literal = path
        .parent()
        .ok_or_else(|| invalid("missing link parent"))?
        .to_owned();
    for part in target.components() {
        match part {
            Component::Normal(name) => literal.push(name),
            Component::CurDir => (),
            Component::ParentDir => {
                literal.pop();
            }
            _ => return Err(invalid("absolute link")),
        }
    }
    if !TREES
        .iter()
        .any(|tree| literal.starts_with(root.join(tree)))
    {
        return Err(invalid("unsafe resource link"));
    }
    symlink(target, path)?;
    if path.canonicalize().as_deref().ok() != Some(literal.as_path()) {
        return Err(invalid("indirect resource link"));
    }
    Ok(())
}

fn tree_modes(path: &Path, readonly: bool) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if meta.is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        if !readonly {
            set_unix_mode(path, 0o700)?;
        }
        for child in fs::read_dir(path)? {
            tree_modes(&child?.path(), readonly)?;
        }
    }
    if readonly {
        set_unix_mode(path, meta.mode() & 0o555)?;
    }
    Ok(())
}

pub(super) struct OpenDesign {
    pub lock: Lock,
    resources: PathBuf,
    state: PathBuf,
    asset: Option<Asset>,
}

impl OpenDesign {
    fn service_data(opts: &ResidentOptions) -> Option<&Path> {
        if opts.platform.starts_with("darwin-") && opts.child_program.ends_with("bin/agent24d") {
            opts.root.parent()
        } else {
            None
        }
    }

    fn service_resources(data: &Path, opts: &ResidentOptions, lock: &Lock) -> Option<PathBuf> {
        let bundle = PathBuf::from(fs::read_to_string(data.join("desktop/app-bundle.path")).ok()?);
        if !bundle.is_absolute() || !bundle.is_dir() || bundle.extension()? != "app" {
            return None;
        }
        verify_bundle(&bundle, &opts.verifier, &lock.macos_team_id).ok()?;
        Some(bundle.join("Contents/Resources"))
    }

    pub fn embedded(opts: &ResidentOptions) -> Result<Self, serde_json::Error> {
        let lock: Lock = serde_json::from_str(include_str!("../../open-design.lock.json"))?;
        let resources = if let Some(data) = Self::service_data(opts) {
            Self::service_resources(data, opts, &lock)
        } else {
            opts.child_program
                .ancestors()
                .nth(2)
                .filter(|dir| dir.join("backend/agent24d") == opts.child_program)
                .map(Path::to_owned)
        };
        let asset = resources
            .as_ref()
            .and_then(|dir| fs::read(dir.join(&lock.manifest)).ok())
            .and_then(|data| serde_json::from_slice::<Asset>(&data).ok())
            .filter(|asset| asset.matches(&lock, &opts.platform));
        let home = std::env::home_dir().unwrap_or_default();
        let app_data = if opts.platform.starts_with("darwin-") {
            home.join("Library/Application Support")
        } else {
            std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from)
        };
        Ok(Self {
            lock,
            resources: resources.unwrap_or_default(),
            state: app_data.join("Agent24/creative/open-design"),
            asset,
        })
    }

    pub fn installed(&self, base: &Path) -> bool {
        self.asset
            .as_ref()
            .is_some_and(|asset| asset.check(&asset.directory(base)).is_ok())
    }

    // launchd may have registered the component before desktop repaired the path.
    pub(super) async fn rediscovered(&self, opts: &ResidentOptions, base: &Path) -> bool {
        Self::service_data(opts).is_some()
            && self
                .verified_asset(opts)
                .await
                .is_ok_and(|(asset, _)| asset.check(&asset.directory(base)).is_ok())
    }

    async fn verified_asset(
        &self,
        opts: &ResidentOptions,
    ) -> Result<(Asset, PathBuf), InstallError> {
        let missing = || invalid("missing or incompatible bundled Open Design manifest");
        // launchd can outlive a move or upgrade. Resolve and verify the current
        // bundle before reading its manifest, including on a cache hit.
        if Self::service_data(opts).is_some() {
            let opts = opts.clone();
            return tokio::task::spawn_blocking(move || {
                let current = Self::embedded(&opts).map_err(|_| missing())?;
                Ok((current.asset.ok_or_else(missing)?, current.resources))
            })
            .await
            .map_err(|e| InstallError::ChildFailed(e.to_string()))?;
        }
        let asset = self.asset.clone().ok_or_else(missing)?;
        if asset.platform == "darwin" {
            // verify-mac-open-design.sh checks every Mach-O and its JIT policy before
            // release. Authenticate the bundle sealing that exact tarball digest.
            let bundle = self
                .resources
                .parent()
                .and_then(Path::parent)
                .ok_or(InstallError::SignatureMismatch)?
                .to_owned();
            let verifier = opts.verifier.clone();
            let team = self.lock.macos_team_id.clone();
            tokio::task::spawn_blocking(move || verify_bundle(&bundle, &verifier, &team))
                .await
                .map_err(|e| InstallError::ChildFailed(e.to_string()))??;
        }
        Ok((asset, self.resources.clone()))
    }

    pub async fn install(
        &self,
        base: PathBuf,
        opts: &ResidentOptions,
    ) -> Result<(), ResidentError> {
        let (asset, _) = self.verified_asset(opts).await?;
        if asset.check(&asset.directory(&base)).is_ok() {
            return Ok(());
        }
        fs::create_dir_all(&opts.root).map_err(InstallError::from)?;
        set_unix_mode(&opts.root, 0o700).map_err(InstallError::from)?;
        crate::storage::private_directory(&base).map_err(InstallError::from)?;
        let file = asset.download(&base).await?;
        tokio::task::spawn_blocking(move || asset.unpack(&base, file))
            .await
            .map_err(|e| InstallError::ChildFailed(e.to_string()))??;
        Ok(())
    }

    fn pgid_path(&self) -> PathBuf {
        self.state.join("runtime/open-design.pgid")
    }

    pub(super) fn live_group(&self) -> Option<Pid> {
        fs::read_to_string(self.pgid_path())
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|pid| *pid > 1)
            .and_then(Pid::from_raw)
            .filter(|pid| test_kill_process_group(*pid).is_ok())
    }

    pub(super) async fn reclaim_orphan(&self, group: Pid) -> Result<(), ResidentError> {
        use rustix::process::{Signal, kill_process, kill_process_group};
        let pid = group.as_raw_nonzero().to_string();
        let output = Command::new("/bin/ps")
            .args(["-ww", "-p", &pid, "-o", "ppid=,pgid=,command="])
            .output()
            .await
            .map_err(|_| ResidentError::OpenDesignRunningInDesktop)?;
        let line = String::from_utf8_lossy(&output.stdout);
        let mut fields = line.split_whitespace();
        let config = self.state.join("agent24-headless.json");
        let suffix = format!("/{} --config {}", ENTRIES[0], config.display());
        if !output.status.success()
            || fields.next() != Some("1")
            || fields.next() != Some(&pid)
            || !line.trim_end().ends_with(&suffix)
        {
            return Err(ResidentError::OpenDesignRunningInDesktop);
        }
        // As for a normal stop, let the launcher shut down its helpers first.
        kill_process(group, Signal::TERM).map_err(|_| ResidentError::Stop)?;
        if !super::wait_group_gone(group, STOP_GRACE).await {
            let _ = kill_process_group(group, Signal::KILL);
            if !super::wait_group_gone(group, super::GONE_WAIT).await {
                return Err(ResidentError::Stop);
            }
        }
        clear_group(&self.pgid_path(), group);
        Ok(())
    }

    pub(super) fn record_group(&self, group: Pid) -> io::Result<PathBuf> {
        let path = self.pgid_path();
        let mut file = tempfile::NamedTempFile::new_in(self.state.join("runtime"))?;
        write!(file, "{}", group.as_raw_nonzero())?;
        file.persist(&path).map_err(|e| e.error)?;
        Ok(path)
    }

    pub async fn command(
        &self,
        base: PathBuf,
        opts: &ResidentOptions,
    ) -> Result<Command, InstallError> {
        let (asset, resources) = self.verified_asset(opts).await?;
        let dir = asset.directory(&base).canonicalize()?;
        let home = std::env::home_dir();
        for ancestor in dir.ancestors() {
            let meta = ancestor.symlink_metadata()?;
            if !safe_ancestor(meta.uid(), meta.mode()) {
                return Err(invalid("unsafe Open Design resource ancestry"));
            }
            if Some(ancestor) == home.as_deref() {
                break;
            }
        }
        asset.check(&dir)?;
        let parent = resources
            .parent()
            .ok_or_else(|| invalid("missing application directory"))?;
        let runtime = if asset.platform == "darwin" {
            let helper = parent.join("Frameworks/Agent24 Helper.app/Contents/MacOS/Agent24 Helper");
            if helper.is_file() {
                helper
            } else {
                parent.join("MacOS/Agent24")
            }
        } else {
            parent.join("agent24-desktop")
        };
        if !self.state.is_absolute() || !runtime.is_absolute() {
            return Err(invalid("missing Open Design runtime or state root"));
        }
        let data = self.state.join("data");
        let run = self.state.join("runtime");
        fs::create_dir_all(&data)?;
        fs::create_dir_all(&run)?;
        let config = self.state.join("agent24-headless.json");
        let mut file = tempfile::NamedTempFile::new_in(&self.state)?;
        writeln!(
            file,
            "{}",
            json!({
                "protocol":2,"pinVersion":asset.version,"resourceSafeBase":dir,
                "resourceRoot":dir.join("open-design"),"runtimeExecutable":runtime,
                "dataRoot":data,"runtimeRoot":run
            })
        )?;
        file.persist(&config).map_err(|e| e.error)?;
        let mut command = Command::new(runtime);
        command
            .current_dir(&dir)
            .arg(dir.join(ENTRIES[0]))
            .arg("--config")
            .arg(config)
            .env_clear()
            .envs(std::env::vars_os().filter(|(k, _)| pass_env(&k.to_string_lossy())))
            .env("ELECTRON_RUN_AS_NODE", "1")
            .env(
                "AGENT24_BIN",
                std::env::var_os("AGENT24_BIN").unwrap_or_else(|| {
                    Self::service_data(opts)
                        .map(|dir| dir.join("bin/agent24"))
                        .filter(|cli| cli.is_file())
                        .unwrap_or_else(|| resources.join("backend/agent24"))
                        .into_os_string()
                }),
            );
        Ok(command)
    }
}

fn verify_bundle(
    bundle: &Path,
    verifier: &super::SharedVerifier,
    team_id: &str,
) -> Result<(), InstallError> {
    verifier.verify(
        bundle,
        &SigningRequirement {
            team_id,
            notarized: false,
        },
    )
}

pub(super) fn clear_group(path: &Path, group: Pid) {
    // The desktop may have replaced our record with its own.
    if fs::read_to_string(path).is_ok_and(|s| s == group.as_raw_nonzero().to_string()) {
        let _ = fs::remove_file(path);
    }
}

fn pass_env(key: &str) -> bool {
    !key.to_ascii_uppercase().starts_with("A24_")
}

fn safe_ancestor(uid: u32, mode: u32) -> bool {
    (uid == 0 || uid == rustix::process::geteuid().as_raw())
        && (mode & 0o1000 != 0 || mode & 0o022 == 0)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Ready {
    r#type: String,
    protocol: u32,
    instance_id: String,
    pin_version: String,
    web_origin: String,
    daemon_origin: String,
    ownership: Ownership,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Ownership {
    owner_pid: i32,
    kind: String,
}

fn origin_port(origin: &str) -> Option<u16> {
    origin
        .strip_suffix('/')
        .unwrap_or(origin)
        .strip_prefix("http://127.0.0.1:")?
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
}

fn parse_ready(line: &str, version: &str, pid: i32) -> Result<u16, String> {
    let error = "invalid Open Design readiness";
    let r: Ready = serde_json::from_str(line).map_err(|_| error)?;
    if r.r#type != "ready"
        || r.protocol != 2
        || r.pin_version != version
        || r.instance_id.is_empty()
        || r.instance_id.contains(char::is_whitespace)
        || r.ownership.kind != "process-tree"
        || r.ownership.owner_pid != pid
        || origin_port(&r.daemon_origin).is_none()
    {
        return Err(error.into());
    }
    origin_port(&r.web_origin).ok_or_else(|| error.into())
}

async fn read_ready(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
    version: &str,
    pid: i32,
) -> Result<u16, String> {
    let mut line = String::new();
    reader
        .take(16385)
        .read_line(&mut line)
        .await
        .map_err(|e| e.to_string())?;
    if line.len() > 16384 || !line.ends_with('\n') {
        return Err("invalid Open Design ready line length".into());
    }
    parse_ready(&line, version, pid)
}

pub(super) async fn ready_port(
    child: &mut Child,
    group: Pid,
    version: &str,
    timeout: Duration,
) -> Result<u16, String> {
    let mut stdout = BufReader::new(child.stdout.take().ok_or("missing Open Design stdout")?);
    let port = tokio::time::timeout(
        timeout,
        read_ready(&mut stdout, version, group.as_raw_nonzero().get()),
    )
    .await
    .map_err(|_| "Open Design readiness timed out")??;
    tokio::spawn(async move {
        let _ = tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await;
    });
    Ok(port)
}

#[cfg(any(test, feature = "test-support"))]
mod fixture;
#[cfg(test)]
mod tests;
