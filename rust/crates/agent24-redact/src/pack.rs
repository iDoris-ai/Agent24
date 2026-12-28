//! Rule packs: the JSON format, the built-in base pack, and loading more.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use regex::{Regex, RegexBuilder};
use regex_syntax::hir::{Hir, HirKind};
use serde::Deserialize;

use crate::{Engine, RedactError, Rule, check_length, placeholder, validators};

const BASE_PACK: &str = include_str!("../packs/base.json");

// Fixed budgets for one pack, so a pack cannot make the table arbitrarily
// large or slow to build. The base pack fits with room to spare.
const MAX_RULES_PER_PACK: usize = 128;
/// All of a pack's patterns, with their fragments written out.
const MAX_PATTERN_BYTES_PER_PACK: usize = 64 * 1024;
/// One compiled pattern, and the cache of its lazy DFA. The base pack's
/// `path-unix` needs just under 5 MiB: it counts 2046 characters of a URL.
const REGEX_SIZE_LIMIT: usize = 6 * 1024 * 1024;
const REGEX_DFA_SIZE_LIMIT: usize = 2 * 1024 * 1024;
/// A label is a few Han characters, so a placeholder cannot be made to read
/// as an address, a number or any other text a rule redacts.
const MAX_LABEL_CHARS: usize = 8;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PackFile {
    pack_id: String,
    version: u32,
    /// New categories and the label each one's placeholder shows.
    #[serde(default)]
    categories: BTreeMap<String, String>,
    /// Pattern fragments, written `{{name}}` in a pattern or in another fragment.
    #[serde(default)]
    defs: BTreeMap<String, String>,
    rules: Vec<RuleSpec>,
    /// Texts this pack must redact; checked when the pack is added.
    #[serde(default)]
    cases: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleSpec {
    id: String,
    category: String,
    /// `regex` crate syntax. See `Rule::re` for the `hit` and `resume` groups.
    pattern: String,
    /// The body of a character class: the character before the hit is not one of these.
    not_before: Option<String>,
    /// The same for the character after the hit.
    not_after: Option<String>,
    validator: Option<String>,
    #[serde(default)]
    post_scan_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    input: String,
    must_redact: Vec<String>,
}

/// What `Engine::load_packs` did with each file it found.
#[derive(Debug, Default)]
pub struct LoadReport {
    /// The `pack_id` of each pack added, in the order added.
    pub loaded: Vec<String>,
    /// Each file (or the directory itself) that was skipped, and why.
    pub rejected: Vec<(PathBuf, RedactError)>,
}

impl Engine {
    /// The built-in base pack alone.
    pub fn base() -> Result<Engine, RedactError> {
        let mut engine = Engine {
            rules: Vec::new(),
            labels: BTreeMap::new(),
            defs: BTreeMap::new(),
            packs: Vec::new(),
            marks: None,
        };
        engine.add_pack(BASE_PACK)?;
        Ok(engine)
    }

    /// Adds every `*.json` pack in `dir`, in file-name order. A pack that
    /// fails is skipped and reported; the table is as it was before that pack.
    // FU: verify a pack's signature before adding it.
    pub fn load_packs(&mut self, dir: &Path) -> LoadReport {
        let mut report = LoadReport::default();
        let mut files: Vec<PathBuf> = match std::fs::read_dir(dir) {
            Ok(entries) => entries.flatten().map(|entry| entry.path()).collect(),
            Err(err) => {
                report
                    .rejected
                    .push((dir.to_owned(), invalid(dir.display(), err)));
                return report;
            }
        };
        files.sort();
        for file in files
            .into_iter()
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
        {
            let source = std::fs::read_to_string(&file).map_err(|err| invalid(file.display(), err));
            match source.and_then(|source| self.add_pack(&source)) {
                Ok(pack_id) => report.loaded.push(pack_id),
                Err(err) => report.rejected.push((file, err)),
            }
        }
        report
    }

    /// Adds one pack from its JSON source and returns its `pack_id`. On any
    /// error the table is unchanged.
    pub fn add_pack(&mut self, source: &str) -> Result<String, RedactError> {
        let file: PackFile = serde_json::from_str(source).map_err(|err| invalid("?", err))?;
        let pack = file.pack_id;
        if pack.is_empty() || self.packs.iter().any(|(id, _)| *id == pack) {
            return Err(invalid(&pack, "pack_id is empty or already loaded"));
        }
        if file.rules.len() > MAX_RULES_PER_PACK {
            return Err(invalid(
                &pack,
                format!("more than {MAX_RULES_PER_PACK} rules"),
            ));
        }
        let mut next = self.clone();
        let han = Regex::new(r"^\p{Han}+$").map_err(|err| invalid(&pack, err))?;
        for (category, label) in file.categories {
            let known = next.labels.get(&category);
            if !han.is_match(&label)
                || label.chars().count() > MAX_LABEL_CHARS
                || known.is_some_and(|l| *l != label)
            {
                let reason = format!(
                    "category {category}: its label must be 1 to {MAX_LABEL_CHARS} Han characters and cannot change"
                );
                return Err(invalid(&pack, reason));
            }
            next.labels.insert(category, label);
        }
        let mut defs = self.defs.clone();
        defs.extend(file.defs);
        let own_rules = next.rules.len();
        let mut budget = MAX_PATTERN_BYTES_PER_PACK;
        for spec in file.rules {
            if next.rules.iter().any(|rule| rule.id == spec.id) {
                return Err(RedactError::RuleConflict {
                    pack,
                    rule: spec.id,
                });
            }
            let rule = compile(spec, &defs, &next.labels, &mut budget)
                .map_err(|reason| invalid(&pack, reason))?;
            next.rules.push(rule);
        }
        if next.packs.is_empty() {
            next.defs = defs;
        }
        // Only a label that some rule writes is a placeholder: a category no
        // rule uses cannot make text pass as redacted already.
        let marks: BTreeSet<String> = next
            .rules
            .iter()
            .filter(|rule| !rule.post_scan_only)
            .map(|rule| regex::escape(&rule.mark))
            .collect();
        let marks = marks.into_iter().collect::<Vec<_>>().join("|");
        next.marks = Some(Regex::new(&marks).map_err(|err| invalid(&pack, err))?);
        if !next.find_raw("", true).is_empty() {
            return Err(invalid(&pack, "a rule hits the empty text"));
        }
        next.packs.push((pack.clone(), file.version));
        // A case holds when each target is in the input and every place it
        // stands is inside one hit of a rule of this pack: a target that some
        // other pack happens to redact proves nothing about this one.
        for (case, Case { input, must_redact }) in file.cases.iter().enumerate() {
            check_length(input)?;
            let own: Vec<_> = next
                .find_raw(input, false)
                .into_iter()
                .filter(|hit| hit.rank >= own_rules)
                .collect();
            let covered = |at: usize, len: usize| {
                own.iter().any(|hit| hit.start <= at && hit.end >= at + len)
            };
            let holds = |secret: &String| {
                !secret.is_empty()
                    && input.contains(secret.as_str())
                    && input
                        .match_indices(secret.as_str())
                        .all(|(at, _)| covered(at, secret.len()))
            };
            if !must_redact.iter().all(holds) {
                return Err(RedactError::CaseFailed { pack, case });
            }
        }
        *self = next;
        Ok(pack)
    }
}

fn invalid(pack: impl ToString, reason: impl ToString) -> RedactError {
    RedactError::InvalidPack {
        pack: pack.to_string(),
        reason: reason.to_string(),
    }
}

fn compile(
    spec: RuleSpec,
    defs: &BTreeMap<String, String>,
    labels: &BTreeMap<String, String>,
    budget: &mut usize,
) -> Result<Rule, String> {
    let id = spec.id;
    let label = labels
        .get(&spec.category)
        .ok_or(format!("rule {id}: category is not declared"))?;
    let validator = match &spec.validator {
        Some(name) => {
            Some(validators::by_name(name).ok_or(format!("rule {id}: no validator {name}"))?)
        }
        None => None,
    };
    let mut full = spec.pattern;
    if !full.contains("(?P<hit>") {
        full = format!("(?P<hit>{full})");
    }
    if let Some(class) = &spec.not_after {
        full = format!("(?:{full})(?:$|[^{class}])");
    }
    let mut expand = |mut pattern: String| {
        // Fragments may hold fragments; a name that is never defined stays and is refused.
        for _ in 0..8 {
            for (name, body) in defs {
                pattern = pattern.replace(&format!("{{{{{name}}}}}"), body);
                if pattern.len() > *budget {
                    return Err(format!(
                        "rule {id}: the pack's patterns are over {MAX_PATTERN_BYTES_PER_PACK} bytes"
                    ));
                }
            }
        }
        if pattern.contains("{{") {
            return Err(format!(
                "rule {id}: a {{{{name}}}} in its pattern is not defined"
            ));
        }
        *budget -= pattern.len();
        let hir = regex_syntax::parse(&pattern).map_err(|err| format!("rule {id}: {err}"))?;
        if can_hit_nothing(&hir) {
            return Err(format!("rule {id}: its hit can be empty"));
        }
        RegexBuilder::new(&pattern)
            .size_limit(REGEX_SIZE_LIMIT)
            .dfa_size_limit(REGEX_DFA_SIZE_LIMIT)
            .build()
            .map_err(|err| format!("rule {id}: {err}"))
    };
    let (re, at_start) = match &spec.not_before {
        Some(class) => (
            expand(format!("[^{class}](?:{full})"))?,
            Some(expand(format!(r"\A(?:{full})"))?),
        ),
        None => (expand(full)?, None),
    };
    Ok(Rule {
        id,
        category: spec.category,
        mark: placeholder(label),
        re,
        at_start,
        validator,
        post_scan_only: spec.post_scan_only,
    })
}

/// Whether the group named `hit` can match the empty string.
fn can_hit_nothing(hir: &Hir) -> bool {
    match hir.kind() {
        HirKind::Capture(group) if group.name.as_deref() == Some("hit") => {
            group.sub.properties().minimum_len() == Some(0)
        }
        HirKind::Capture(group) => can_hit_nothing(&group.sub),
        HirKind::Repetition(repeat) => can_hit_nothing(&repeat.sub),
        HirKind::Concat(parts) | HirKind::Alternation(parts) => parts.iter().any(can_hit_nothing),
        _ => false,
    }
}
