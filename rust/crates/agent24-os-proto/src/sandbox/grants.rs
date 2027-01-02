//! Sandbox declarations from the host's reviewed catalogs and first-party list.
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::Deserialize;

use super::ProfileError;

#[derive(Deserialize)]
pub(super) struct Groups {
    mach: BTreeMap<String, Vec<String>>,
    system_exec: BTreeMap<String, Vec<PathBuf>>,
}

impl Groups {
    pub fn load() -> Result<Self, ProfileError> {
        serde_json::from_str(include_str!("../../sandbox-groups.json"))
            .map_err(|e| ProfileError(format!("invalid sandbox group table: {e}")))
    }

    pub fn services(&self, name: &str) -> Result<&[String], ProfileError> {
        self.mach
            .get(name)
            .map(Vec::as_slice)
            .ok_or_else(|| ProfileError(format!("unknown sandbox mach group {name:?}")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteRule {
    OfficePipe,
    ReadOnlyData(PathBuf),
}

fn plain_relative(path: &str) -> bool {
    !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && !path.split('/').any(|s| matches!(s, "" | "." | ".."))
}

/// Relative paths retain their anchor until the launch directories are canonical.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecRoot {
    pub(super) path: PathBuf,
    pub(super) directory: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Vec<String>")]
pub struct SandboxGrants {
    pub exec_roots: Vec<ExecRoot>,
    pub mach_groups: Vec<String>,
    pub write_rules: Vec<WriteRule>,
    #[cfg(test)]
    pub(crate) fixture_programs: &'static [&'static str],
}

impl SandboxGrants {
    /// Combine independently validated declarations, preserving their order.
    pub fn union_with(&mut self, other: &Self) {
        fn extend_unique<T: Clone + PartialEq>(target: &mut Vec<T>, source: &[T]) {
            for entry in source {
                if !target.contains(entry) {
                    target.push(entry.clone());
                }
            }
        }
        extend_unique(&mut self.exec_roots, &other.exec_roots);
        extend_unique(&mut self.mach_groups, &other.mach_groups);
        extend_unique(&mut self.write_rules, &other.write_rules);
    }
}

impl TryFrom<Vec<String>> for SandboxGrants {
    type Error = ProfileError;

    fn try_from(entries: Vec<String>) -> Result<Self, Self::Error> {
        let groups = Groups::load()?;
        let mut grants = Self::default();
        let mut seen = BTreeSet::new();
        for entry in &entries {
            if !seen.insert(entry) {
                return Err(ProfileError(format!("duplicate sandbox entry {entry:?}")));
            }
            if entry == "office_pipe" {
                grants.write_rules.push(WriteRule::OfficePipe);
            } else if let Some(name) = entry.strip_prefix("mach:") {
                groups.services(name)?;
                grants.mach_groups.push(name.to_owned());
            } else if let Some(name) = entry.strip_prefix("exec-system:") {
                let paths = groups.system_exec.get(name).ok_or_else(|| {
                    ProfileError(format!("unknown sandbox system executable group {name:?}"))
                })?;
                grants.exec_roots.extend(paths.iter().map(|path| ExecRoot {
                    path: path.clone(),
                    directory: false,
                }));
            } else if let Some(path) = entry.strip_prefix("readonly:data/") {
                let Some(dir) = path.strip_suffix('/').filter(|dir| plain_relative(dir)) else {
                    return Err(ProfileError(format!(
                        "invalid sandbox entry {entry:?}: expected readonly:data/<relative directory>/"
                    )));
                };
                grants.write_rules.push(WriteRule::ReadOnlyData(dir.into()));
            } else if let Some(path) = entry.strip_prefix("exec:") {
                let relative = path.strip_suffix('/').unwrap_or(path);
                if !(relative.starts_with("package/") || relative.starts_with("data/"))
                    || !plain_relative(relative)
                {
                    return Err(ProfileError(format!(
                        "invalid sandbox exec path {path:?}: expected package/ or data/ and a plain relative path"
                    )));
                }
                grants.exec_roots.push(ExecRoot {
                    path: relative.into(),
                    directory: path.ends_with('/'),
                });
            } else {
                return Err(ProfileError(format!("unknown sandbox entry {entry:?}")));
            }
        }
        for root in &grants.exec_roots {
            let Ok(path) = root.path.strip_prefix("data") else {
                continue;
            };
            if !grants.write_rules.iter().any(|rule| {
                matches!(rule, WriteRule::ReadOnlyData(dir)
                    if path.starts_with(dir) && (root.directory || path != dir))
            }) {
                return Err(ProfileError(format!(
                    "exec:{} must be inside a declared readonly:data/<relative directory>/",
                    root.path.display()
                )));
            }
        }
        Ok(grants)
    }
}
