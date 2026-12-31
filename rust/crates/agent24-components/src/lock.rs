//! `ComponentLock` (ADR-038 D2, schema 2): the one lock format for every component that
//! Agent24 downloads. Parsing is strict: unknown fields, other schema versions and
//! structurally unsafe values are rejected. Schema 1 is not readable at all: every
//! shipped lock (iDoris, Hyphae since C1b) is schema 2.

use semver::Version;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

pub const SCHEMA: u32 = 2;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentLock {
    pub schema: u32,
    pub id: String,
    /// Release tag including the leading `v`; also the managed-root version directory.
    pub version: String,
    pub source: Source,
    /// May be absent only when every asset has its own `url`.
    #[serde(default)]
    pub contract: Option<Contract>,
    /// GitHub release base. May be absent only when every asset has its own `url`.
    #[serde(default)]
    pub release_url_base: Option<String>,
    /// Keyed by `<os>-<arch>` (`darwin-arm64`); a platform without an asset has no key.
    pub assets: BTreeMap<String, Asset>,
    /// Required as soon as any `darwin-*` asset exists.
    #[serde(default)]
    pub signing: Option<Signing>,
    #[serde(default)]
    pub reproducible: Option<Reproducible>,
    #[serde(default)]
    pub stop_grace_ms: Option<u64>,
    /// Consecutive failed health samples before `ready -> degraded` (ADR-038 D5,
    /// "N 锁里可配，默认 3"). Absent keeps the default; the consumer clamps the range.
    #[serde(default)]
    pub health_failures_before_degraded: Option<u32>,
    /// Capabilities (能力) this component provides. Not an authorization input (D7).
    pub provides: Vec<Provides>,
    /// Kernel permissions the component asks for (D7). Not a capability token list.
    pub requires: Requires,
    /// Assurance levels with provenance (iDoris L1-L6); not capabilities.
    #[serde(default)]
    pub assurance: Vec<Assurance>,
    /// How the kernel starts the component after install (R-43). A lock without it is
    /// never started by the generic lifecycle (iDoris and Hyphae have their own paths).
    #[serde(default)]
    pub run: Option<Run>,
    /// Data files the kernel downloads, verifies and deletes for the component.
    #[serde(default)]
    pub content: Vec<Content>,
    /// Single directory name under the component's base for `content`. Read it
    /// through [`ComponentLock::content_dir`], which applies the default.
    #[serde(default)]
    pub content_dir: Option<String>,
    /// The component serves its own interface at this path of its loopback port.
    #[serde(default)]
    pub ui: Option<Ui>,
    /// When the kernel starts the component. Absent is `on_demand`.
    #[serde(default)]
    pub start: Start,
}

pub const DEFAULT_CONTENT_DIR: &str = "content";

/// The only template variables `run.args` may use. `{content_files}` expands to one
/// argument per installed content file, so it must be a whole array element.
pub const RUN_ARG_PORT: &str = "{port}";
pub const RUN_ARG_DATA_DIR: &str = "{data_dir}";
pub const RUN_ARG_CONTENT_FILES: &str = "{content_files}";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Start {
    /// Started the first time something uses it.
    #[default]
    OnDemand,
    /// Started once the kernel is ready and idle; never blocks kernel start-up.
    Background,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ui {
    pub path: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Content {
    pub id: String,
    /// File name inside `content_dir`.
    pub file: String,
    pub url: String,
    pub bytes: u64,
    pub sha256: String,
    pub default: bool,
    #[serde(default)]
    pub lang: Option<String>,
    pub name: Localized,
    pub summary: Localized,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub form: RunForm,
    /// Arguments for the first listed executable, run as argv without a shell. `{port}`
    /// is the loopback port the kernel picked, `{data_dir}` the component's own data
    /// directory, `{content_files}` every installed content file. Any other `{...}` is
    /// refused when the lock is parsed.
    #[serde(default)]
    pub args: Vec<String>,
    /// `GET http://127.0.0.1:{port}<path>` answering 2xx means ready. Asked without
    /// credentials, also when `secret` is declared.
    pub ready_http_path: String,
    /// How the kernel hands the process a fresh secret on every start. Absent: no
    /// secret, stdin is closed.
    #[serde(default)]
    pub secret: Option<RunSecret>,
    /// Fixed environment variables for the process (COMPONENT-SPEC-v1 甲.5, J-19), set
    /// after the kernel's own. Values may use `{port}` and `{data_dir}`. Names in
    /// [`RUN_ENV_RESERVED`] or starting with one of [`RUN_ENV_RESERVED_PREFIXES`] are
    /// refused when the lock is parsed. Absent: nothing is added.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Ready breakdown (COMPONENT-SPEC-v1 甲.5, J-20): the name of a top-level boolean
    /// in the `ready_http_path` answer. `false` there is `degraded`, `true` is `ready`.
    /// Absent: a 2xx answer is all there is to ready.
    #[serde(default)]
    pub ready_flag: Option<String>,
    /// Top-level string keys of the same answer, tried in order for the `degraded`
    /// reason. At most [`RUN_READY_REASONS_MAX`]; only with `ready_flag`.
    #[serde(default)]
    pub ready_reasons: Vec<String>,
}

/// At most this many `run.ready_reasons`.
pub const RUN_READY_REASONS_MAX: usize = 4;
/// Largest `stop_grace_ms` a lock may ask for (the kernel's own cap on the stop grace).
pub const STOP_GRACE_MAX_MS: u64 = 30_000;

/// A key name of the ready answer: 1 to 64 ASCII letters, digits, `_` or `-`.
fn ready_key(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `run.env` names the kernel sets itself or that change how a program loads code.
/// Compared without regard to case.
pub const RUN_ENV_RESERVED: &[&str] = &["PATH", "HOME", "TMPDIR", "LANG", "NODE_OPTIONS"];
/// `run.env` name prefixes refused for the same reason (dynamic loader variables).
pub const RUN_ENV_RESERVED_PREFIXES: &[&str] = &["DYLD_", "LD_"];
/// At most this many `run.env` entries.
pub const RUN_ENV_MAX_ENTRIES: usize = 32;
/// At most this many bytes of `run.env` names and values together.
pub const RUN_ENV_MAX_BYTES: usize = 8192;

/// `run.secret` (COMPONENT-SPEC-v1 甲.5, J-12). `stdin` is the only value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunSecret {
    /// One line on stdin: 64 lowercase hex characters and `\n`, then end of file. The
    /// kernel sends it back as `Authorization: Bearer` on its own requests.
    Stdin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunForm {
    /// A long-running process the kernel starts and stops.
    Resident,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub repo: String,
    pub commit: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contract {
    pub name: String,
    pub major: u64,
    pub min_minor: u64,
    pub tested: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Asset {
    pub name: String,
    /// Digest of the artifact as published, i.e. after signing.
    pub sha256: String,
    pub files: Vec<String>,
    /// Paths inside the artifact that D2a verifies one by one. Never empty.
    pub executables: Vec<String>,
    /// Where the artifact is published when that is not `release_url_base`. A host
    /// outside GitHub is only fetched for an embedded lock ([`VerifiedLock`]).
    #[serde(default)]
    pub url: Option<String>,
    /// Exact size of the artifact. Required with `url` or `signing.unsigned`.
    #[serde(default)]
    pub bytes: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signing {
    /// Either this pair, or `unsigned` alone.
    #[serde(default)]
    pub macos_team_id: String,
    #[serde(default)]
    pub notarized: bool,
    /// The reason a third-party program without our Team ID is accepted on its
    /// sha256 and size alone. Only honoured for an embedded lock ([`VerifiedLock`]).
    #[serde(default)]
    pub unsigned: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reproducible {
    pub toolchain: String,
    pub recipe: String,
    /// Digest before signing, compared by the reproduction CI (never by the downloader).
    pub unsigned_sha256: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Localized {
    pub zh: String,
    pub en: String,
    pub th: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provides {
    pub id: String,
    /// Display text is optional: Hyphae's published lock carries ids only, and the
    /// lock is copied byte for byte (ADR-038 §7.4), so a missing name is not invalid.
    #[serde(default)]
    pub name: Option<Localized>,
    #[serde(default)]
    pub summary: Option<Localized>,
    #[serde(default)]
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requires {
    #[serde(default)]
    pub kernel: Vec<String>,
    #[serde(default)]
    pub operations: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assurance {
    pub id: String,
    pub source: String,
}

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("invalid component lock JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid component lock field: {0}")]
    Invalid(&'static str),
    #[error("component lock schema {0} is not readable here (expected 2)")]
    Schema(u32),
    #[error("invalid component lock field run.env: {0}")]
    RunEnv(String),
}

fn require(valid: bool, field: &'static str) -> Result<(), LockError> {
    valid.then_some(()).ok_or(LockError::Invalid(field))
}

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `<os>-<arch>` key of the host, or None for a platform with no defined key.
pub fn platform_key(os: &str, arch: &str) -> Option<String> {
    let os = match os {
        "macos" | "darwin" => "darwin",
        "linux" => "linux",
        _ => return None,
    };
    let arch = match arch {
        "aarch64" | "arm64" => "arm64",
        "x86_64" | "x64" => "x64",
        _ => return None,
    };
    Some(format!("{os}-{arch}"))
}

/// Rust target triple (`aarch64-apple-darwin`) to platform key, for schema-1 readers.
pub fn platform_key_from_triple(triple: &str) -> Option<String> {
    let mut parts = triple.split('-');
    let arch = parts.next()?;
    let _vendor = parts.next()?;
    platform_key(parts.next()?, arch)
}

/// Safe relative path inside an artifact. Delegates to the shared checker.
pub(crate) fn clean_relative(path: &str) -> bool {
    crate::integrity::is_safe_relative(path)
}

/// One path segment: a file or directory name, never a path.
fn single_segment(name: &str) -> bool {
    clean_relative(name) && !name.contains(['/', '\\']) && name != ".."
}

/// An absolute https URL without credentials or a fragment.
fn https_url(value: &str) -> bool {
    !value.contains(|c: char| c.is_whitespace() || c.is_control() || c == '\\')
        && url::Url::parse(value).is_ok_and(|url| {
            url.scheme() == "https"
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
        })
}

/// `/path` served on the component's own loopback port.
fn http_path(path: &str) -> bool {
    path.starts_with('/') && !path.contains(|c: char| c.is_whitespace() || c.is_control())
}

/// Every `{...}` in a `run.args` element is one of the three known variables, and
/// `{content_files}` is the whole element.
fn run_arg_ok(arg: &str) -> bool {
    let mut rest = arg;
    while let Some(open) = rest.find('{') {
        let Some(len) = rest[open..].find('}') else {
            break;
        };
        let variable = &rest[open..=open + len];
        if ![RUN_ARG_PORT, RUN_ARG_DATA_DIR, RUN_ARG_CONTENT_FILES].contains(&variable) {
            return false;
        }
        rest = &rest[open + len + 1..];
    }
    !arg.contains(RUN_ARG_CONTENT_FILES) || arg == RUN_ARG_CONTENT_FILES
}

/// `run.env`: names that are environment variable names and not reserved, values that
/// use only `{port}` and `{data_dir}` and hold no NUL, within the size limits.
fn check_run_env(env: &BTreeMap<String, String>) -> Result<(), LockError> {
    let refuse = |message: String| Err(LockError::RunEnv(message));
    if env.len() > RUN_ENV_MAX_ENTRIES {
        return refuse(format!(
            "{} entries, at most {RUN_ENV_MAX_ENTRIES}",
            env.len()
        ));
    }
    let bytes: usize = env.iter().map(|(k, v)| k.len() + v.len()).sum();
    if bytes > RUN_ENV_MAX_BYTES {
        return refuse(format!(
            "{bytes} bytes of names and values, at most {RUN_ENV_MAX_BYTES}"
        ));
    }
    for (name, value) in env {
        let mut chars = name.bytes();
        let shaped = chars
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            && chars.all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !shaped {
            return refuse(format!(
                "{name:?} is not an environment variable name (letters, digits and _, not starting with a digit)"
            ));
        }
        let upper = name.to_ascii_uppercase();
        if RUN_ENV_RESERVED.contains(&upper.as_str())
            || RUN_ENV_RESERVED_PREFIXES
                .iter()
                .any(|prefix| upper.starts_with(prefix))
        {
            return refuse(format!(
                "{name} is reserved (the kernel sets PATH, HOME, TMPDIR and LANG; NODE_OPTIONS, DYLD_* and LD_* are refused)"
            ));
        }
        if value.contains('\0') {
            return refuse(format!("the value of {name} contains NUL"));
        }
        if !run_arg_ok(value) || value.contains(RUN_ARG_CONTENT_FILES) {
            return refuse(format!(
                "the value of {name} uses a template variable other than {RUN_ARG_PORT} and {RUN_ARG_DATA_DIR}"
            ));
        }
    }
    Ok(())
}

/// A lock that came from a constant compiled into this binary: the only kind the
/// execution registry accepts, and the only kind for which a download outside GitHub
/// or an unsigned third-party program is honoured. [`ComponentLock::parse`] alone is a
/// structure check and grants none of that.
///
/// There is no constructor from an owned or borrowed runtime string, no `Deserialize`
/// and no mutable access to the lock inside.
#[derive(Debug)]
pub struct VerifiedLock(ComponentLock);

impl VerifiedLock {
    /// `json` is an `include_str!` of a file under the repository's `locks/`.
    pub fn embedded(json: &'static str) -> Result<Self, LockError> {
        ComponentLock::parse(json).map(Self)
    }

    /// Fixture locks for tests in this and dependent crates.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(lock: ComponentLock) -> Self {
        Self(lock)
    }
}

impl std::ops::Deref for VerifiedLock {
    type Target = ComponentLock;
    fn deref(&self) -> &ComponentLock {
        &self.0
    }
}

impl ComponentLock {
    pub fn parse(json: &str) -> Result<Self, LockError> {
        // Read the schema first so a schema-1 file reports a version error, not a
        // confusing unknown-field error.
        #[derive(Deserialize)]
        struct Probe {
            schema: u32,
        }
        let probe: Probe = serde_json::from_str(json)?;
        if probe.schema != SCHEMA {
            return Err(LockError::Schema(probe.schema));
        }
        let lock: Self = serde_json::from_str(json)?;
        lock.validate()?;
        Ok(lock)
    }

    pub fn validate(&self) -> Result<(), LockError> {
        require(self.schema == SCHEMA, "schema")?;
        let id_ok = |s: &str, min: usize, max: usize| {
            (min..=max).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && s.as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        };
        require(id_ok(&self.id, 1, 32), "id")?;
        let tag = self
            .version
            .strip_prefix('v')
            .ok_or(LockError::Invalid("version"))?;
        require(
            Version::parse(tag).is_ok_and(|v| v.pre.is_empty() && v.build.is_empty()),
            "version",
        )?;
        require(is_lower_hex(&self.source.commit, 40), "source.commit")?;
        require(
            self.source.repo.starts_with("https://github.com/"),
            "source.repo",
        )?;
        if let Some(contract) = &self.contract {
            require(!contract.name.is_empty(), "contract.name")?;
            require(self.accepts_contract(&contract.tested), "contract.tested")?;
        }
        let unsigned = self.signing.as_ref().is_some_and(|s| s.unsigned.is_some());
        require(!self.assets.is_empty(), "assets")?;
        let mut macos = false;
        for (platform, asset) in &self.assets {
            let (os, arch) = platform
                .split_once('-')
                .ok_or(LockError::Invalid("assets.platform"))?;
            require(
                matches!(os, "darwin" | "linux") && matches!(arch, "arm64" | "x64"),
                "assets.platform",
            )?;
            macos |= os == "darwin";
            require(
                !asset.name.is_empty() && clean_relative(&asset.name) && !asset.name.contains('/'),
                "assets.name",
            )?;
            require(is_lower_hex(&asset.sha256, 64), "assets.sha256")?;
            match &asset.url {
                Some(url) => require(https_url(url), "assets.url")?,
                // A release asset: the pair every lock carried before `url` existed.
                None => {
                    require(self.release_url_base.is_some(), "release_url_base")?;
                    require(self.contract.is_some(), "contract")?;
                }
            }
            match asset.bytes {
                Some(bytes) => require(bytes > 0, "assets.bytes")?,
                None => require(asset.url.is_none() && !unsigned, "assets.bytes")?,
            }
            let mut seen = BTreeSet::new();
            require(!asset.files.is_empty(), "assets.files")?;
            for file in &asset.files {
                require(clean_relative(file) && seen.insert(file), "assets.files")?;
            }
            require(!asset.executables.is_empty(), "assets.executables")?;
            let mut exes = BTreeSet::new();
            for exe in &asset.executables {
                require(seen.contains(exe) && exes.insert(exe), "assets.executables")?;
            }
        }
        match &self.signing {
            // One or the other, never both: an unsigned lock names no team.
            Some(s) if s.unsigned.is_some() => require(
                s.unsigned.as_deref().is_some_and(|r| !r.trim().is_empty())
                    && s.macos_team_id.is_empty()
                    && !s.notarized,
                "signing.unsigned",
            )?,
            Some(s) => require(
                s.macos_team_id.len() == 10
                    && s.macos_team_id
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()),
                "signing.macos_team_id",
            )?,
            // Our own macOS assets must be signed: no signing section, no valid lock.
            None => require(!macos, "signing")?,
        }
        if let Some(r) = &self.reproducible {
            require(
                !r.toolchain.is_empty() && !r.recipe.is_empty(),
                "reproducible",
            )?;
            for (platform, hash) in &r.unsigned_sha256 {
                require(
                    self.assets.contains_key(platform) && is_lower_hex(hash, 64),
                    "reproducible.unsigned_sha256",
                )?;
            }
        }
        if let Some(raw) = &self.release_url_base {
            let base = url::Url::parse(raw).map_err(|_| LockError::Invalid("release_url_base"))?;
            let repo_path = self
                .source
                .repo
                .trim_start_matches("https://github.com")
                .trim_end_matches('/');
            let expected = format!("{repo_path}/releases/download");
            // Url removes an explicit :443, so also check the original authority.
            require(
                base.scheme() == "https"
                    && base.host_str() == Some("github.com")
                    && raw.split('/').nth(2) == Some("github.com")
                    && (base.path() == expected
                        || base.path().starts_with(&format!("{expected}/")))
                    && base.username().is_empty()
                    && base.password().is_none()
                    && base.query().is_none()
                    && base.fragment().is_none()
                    && !raw.contains(|c: char| c.is_whitespace() || c == '\\'),
                "release_url_base",
            )?;
        }
        if let Some(run) = &self.run {
            require(http_path(&run.ready_http_path), "run.ready_http_path")?;
            require(run.args.iter().all(|arg| run_arg_ok(arg)), "run.args")?;
            check_run_env(&run.env)?;
            require(
                run.ready_flag.as_deref().is_none_or(ready_key),
                "run.ready_flag",
            )?;
            require(
                run.ready_reasons.len() <= RUN_READY_REASONS_MAX
                    && (run.ready_reasons.is_empty() || run.ready_flag.is_some())
                    && run.ready_reasons.iter().all(|key| ready_key(key)),
                "run.ready_reasons",
            )?;
        }
        require(
            self.stop_grace_ms.is_none_or(|ms| ms <= STOP_GRACE_MAX_MS),
            "stop_grace_ms",
        )?;
        if let Some(dir) = &self.content_dir {
            require(single_segment(dir), "content_dir")?;
        }
        if let Some(ui) = &self.ui {
            require(http_path(&ui.path), "ui.path")?;
        }
        let mut content_ids = BTreeSet::new();
        let mut content_files = BTreeSet::new();
        for item in &self.content {
            require(
                id_ok(&item.id, 1, 32) && content_ids.insert(&item.id),
                "content.id",
            )?;
            require(
                single_segment(&item.file) && content_files.insert(&item.file),
                "content.file",
            )?;
            require(https_url(&item.url), "content.url")?;
            require(item.bytes > 0, "content.bytes")?;
            require(is_lower_hex(&item.sha256, 64), "content.sha256")?;
        }
        let mut ids = BTreeSet::new();
        for p in &self.provides {
            // Registered-id check lives in docs/capabilities/REGISTRY.md. The drift
            // test (`registry_lists_every_capability_id_the_components_emit`) reads
            // this field; the parser only checks the id shape. MCP ids are exempt
            // and never appear in a lock.
            require(id_ok(&p.id, 2, 32) && ids.insert(&p.id), "provides.id")?;
        }
        Ok(())
    }

    pub fn asset_for(&self, platform: &str) -> Option<&Asset> {
        self.assets.get(platform)
    }

    pub fn asset_url(&self, asset: &Asset) -> String {
        if let Some(url) = &asset.url {
            return url.clone();
        }
        // `validate` requires the base for every asset without its own `url`.
        let base = self.release_url_base.as_deref().unwrap_or_default();
        format!(
            "{}/{}/{}",
            base.trim_end_matches('/'),
            self.version,
            asset.name
        )
    }

    pub fn content_dir(&self) -> &str {
        self.content_dir.as_deref().unwrap_or(DEFAULT_CONTENT_DIR)
    }

    /// Contract acceptance (D3): same major, minor at least `min_minor`.
    /// Accepts both `major.minor` (CLI `contract_version`, ADR-038 §7.2) and a full
    /// `major.minor.patch` semver (iDoris HTTP).
    pub fn accepts_contract(&self, version: &str) -> bool {
        self.contract.as_ref().is_some_and(|contract| {
            contract_version(version).is_some_and(|(major, minor)| {
                major == contract.major && minor >= contract.min_minor
            })
        })
    }
}

/// `major.minor` or a plain `major.minor.patch` (no pre-release or build metadata).
fn contract_version(version: &str) -> Option<(u64, u64)> {
    if version.split('.').count() == 2 {
        // Same digit rules as semver (no leading zeros, no signs) via a zero patch.
        return contract_version(&format!("{version}.0"));
    }
    Version::parse(version)
        .ok()
        .filter(|v| v.pre.is_empty() && v.build.is_empty())
        .map(|v| (v.major, v.minor))
}

/// A small valid lock for tests in this and dependent crates.
#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::unwrap_used)]
pub fn test_lock() -> ComponentLock {
    ComponentLock::parse(TEST_LOCK).unwrap()
}

#[cfg(any(test, feature = "test-support"))]
pub const TEST_LOCK: &str = r#"{
  "schema": 2,
  "id": "demo",
  "version": "v1.2.3",
  "source": { "repo": "https://github.com/example/demo", "commit": "0123456789abcdef0123456789abcdef01234567" },
  "contract": { "name": "demo-http", "major": 1, "min_minor": 1, "tested": "1.2.0" },
  "release_url_base": "https://github.com/example/demo/releases/download",
  "assets": {
    "darwin-arm64": {
      "name": "demo-v1.2.3-darwin-arm64.tar.gz",
      "sha256": "ab46e0180090ef5143b8fb6ea98b0333f2ef9c3a137bab2dc3cf7307960476d5",
      "files": ["demo", "config/a.yaml"],
      "executables": ["demo"]
    }
  },
  "signing": { "macos_team_id": "HYAP444FN9", "notarized": true },
  "provides": [
    { "id": "demo-cap",
      "name": { "zh": "演示", "en": "Demo", "th": "สาธิต" },
      "summary": { "zh": "演示能力", "en": "A demo capability", "th": "สาธิต" },
      "tools": ["demo.run"] }
  ],
  "requires": { "kernel": ["events"], "operations": [] },
  "assurance": []
}"#;

#[cfg(test)]
mod tests;
