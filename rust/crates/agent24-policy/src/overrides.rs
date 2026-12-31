//! H2: user-local risk overrides.
//!
//! A conservative default that cannot be relaxed is a feature users switch off.
//! Every MCP tool is classified `external` (E1) because it is third-party code
//! whose effects we cannot bound — correct, but it means a filesystem MCP
//! server prompts on every `read_file`, and after the third prompt the user
//! disconnects the server. This is the release valve: the person who owns the
//! machine marks that server's read-only tools `read` and they stop gating.
//!
//! ## Why this exists next to D3 Guardian rather than instead of it
//!
//! Guardian can already auto-approve low-risk gated calls, but it is a model
//! inference: non-deterministic, re-run per call, and OFF by default because
//! letting a model approve tool calls must be a deliberate operator choice.
//! An override is the opposite kind of thing — a rule the user wrote down, that
//! holds identically every time, that they can list and revoke.
//!
//! The two compose without a precedence fight, because they act at different
//! points: an override decides the CLASS, the class decides whether the gate
//! runs at all, and only then does the gate consult Guardian. Relaxing a tool
//! to `read` therefore doesn't "beat" Guardian — it means there is no gated
//! call for Guardian to have an opinion about.
//!
//! ## The inviolable rule
//!
//! **This store is user-local and is NEVER written by a module, persona, or MCP
//! server.** A package may declare what tools it wants; only the user decides
//! how far to trust them. An install path that could write here would let a
//! marketplace entry ship its own exemption.
//!
//! ## A rule covers the definitions it was confirmed for (D③-S1)
//!
//! A tool whose definition comes from outside (an MCP tool) has a definition
//! fingerprint. When the user writes a rule, the tools it matches at that
//! moment are recorded with their fingerprints. Such a tool gets the rule's
//! class only while it is one of those and its fingerprint is unchanged; a
//! tool the server adds later, or one whose definition has changed, matches
//! the pattern by name and still keeps its declared class until the user
//! writes the rule again. Tools without a fingerprint are matched by name
//! alone, as before.
//!
//! That holds for a rule that RELAXES such a tool. A rule that makes it no
//! easier to run than its declared `external` (`write_local`, `exec`) is the
//! user tightening, and applies by name whatever the definition: otherwise
//! the other side could take the user's restriction off by rewording a
//! description.

use std::collections::BTreeMap;
use std::sync::RwLock;

use agent24_protocol::RiskClass;
use agent24_store::{RiskOverrideBinding, RiskOverrideRow, Store, StoreError};
use agent24_tools::RiskOverrides;

/// Glob match over a tool name supporting `*` (any run, including empty) and
/// `?` (exactly one char).
///
/// Hand-rolled rather than pulled from a crate for one reason that matters: the
/// classic two-pointer algorithm below backtracks only to the last `*`, so it
/// is O(n·m) worst case with no recursion. A regex translation of user-supplied
/// patterns would put catastrophic backtracking on the approval path, which is
/// the last place that belongs.
pub fn glob_match(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut pi, mut ni) = (0usize, 0usize);
    // Position to resume from if the current `*` expansion turns out too short.
    let (mut star, mut resume) = (None, 0usize);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            resume = ni;
            pi += 1;
        } else if let Some(s) = star {
            // Backtrack: let the last `*` swallow one more character.
            pi = s + 1;
            resume += 1;
            ni = resume;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// Whether `class` lets a call skip more review than `external`, the class
/// every fingerprinted tool declares. Only such a rule has to be confirmed
/// for the tool's definition (D③-S1).
fn relaxes_external(class: RiskClass) -> bool {
    class.escape_rank() > RiskClass::External.escape_rank()
}

/// How specific a pattern is. More literal characters = more specific, and a
/// pattern with no wildcards at all outranks every glob regardless of length —
/// naming one tool exactly is a stronger statement of intent than any pattern
/// that happens to cover it.
fn specificity(pattern: &str) -> usize {
    let literals = pattern.chars().filter(|c| !matches!(c, '*' | '?')).count();
    if pattern.contains(['*', '?']) {
        literals
    } else {
        literals + 1000
    }
}

/// The user's rules, resolved against tool names.
///
/// Rules are snapshotted into memory at load; [`Self::reload`] refreshes them
/// after a write. Resolution happens on the dispatch path, so it must not touch
/// the database.
pub struct RiskOverrideStore {
    rules: RwLock<Rules>,
    /// Held by [`Self::reload`] from its read to its publish, so a reload
    /// that started later is never overwritten by an earlier one that
    /// publishes late (a rule the user just removed coming back).
    reload_lock: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct Rules {
    /// Sorted at load: most specific first, then pattern ascending so equally
    /// specific rules resolve the same way on every process start (insertion
    /// order would not).
    sorted: Vec<(String, RiskClass)>,
    /// pattern → tool → the fingerprint the rule was confirmed for (D③-S1).
    bindings: BTreeMap<String, BTreeMap<String, String>>,
}

/// How the rule that governs a fingerprinted tool stands towards the tool's
/// current definition (D③-S1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverrideBinding {
    /// No rule matches the tool's name.
    NoRule,
    /// The governing rule was confirmed for this definition and applies.
    Current(RiskClass),
    /// The governing rule matches the name only, so it does not apply.
    /// `changed` is true when it once covered this tool under another
    /// definition (or predates recorded definitions), false when the tool is
    /// simply one the rule was never confirmed for.
    NotConfirmed { pattern: String, changed: bool },
}

impl RiskOverrideStore {
    pub fn from_rows(rows: Vec<RiskOverrideRow>) -> Self {
        Self::from_rows_and_bindings(rows, Vec::new())
    }

    pub fn from_rows_and_bindings(
        rows: Vec<RiskOverrideRow>,
        bindings: Vec<RiskOverrideBinding>,
    ) -> Self {
        let store = Self {
            rules: RwLock::new(Rules::default()),
            reload_lock: tokio::sync::Mutex::new(()),
        };
        store.replace(rows, bindings);
        store
    }

    /// Load the user's rules from the database: rules and bindings from one
    /// snapshot, so no class is paired with another write's bindings.
    pub async fn load(store: &Store) -> Result<Self, StoreError> {
        let (rows, bindings) = store.risk_override_snapshot().await?;
        Ok(Self::from_rows_and_bindings(rows, bindings))
    }

    /// Re-read after the user adds or removes a rule.
    pub async fn reload(&self, store: &Store) -> Result<(), StoreError> {
        self.reload_paused(store, async {}).await
    }

    /// [`Self::reload`] with `before_publish` awaited between the read and
    /// the publish: the test seam for overlapping reloads.
    async fn reload_paused(
        &self,
        store: &Store,
        before_publish: impl std::future::Future<Output = ()>,
    ) -> Result<(), StoreError> {
        let _serial = self.reload_lock.lock().await;
        let (rows, bindings) = store.risk_override_snapshot().await?;
        before_publish.await;
        self.replace(rows, bindings);
        Ok(())
    }

    fn replace(&self, rows: Vec<RiskOverrideRow>, bound: Vec<RiskOverrideBinding>) {
        let mut sorted: Vec<(String, RiskClass)> = rows
            .into_iter()
            .map(|r| (r.pattern, r.risk_class))
            .collect();
        sorted.sort_by(|a, b| {
            specificity(&b.0)
                .cmp(&specificity(&a.0))
                .then_with(|| a.0.cmp(&b.0))
        });
        let mut bindings: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for binding in bound {
            bindings
                .entry(binding.pattern)
                .or_default()
                .insert(binding.tool, binding.fingerprint);
        }
        let rules = Rules { sorted, bindings };
        match self.rules.write() {
            Ok(mut guard) => *guard = rules,
            // A poisoned lock means a panic while holding it. The guard is
            // recovered and overwritten with the new snapshot all the same:
            // these rows were just read from the database, so they are the
            // user's current rules, and refusing to install them would leave
            // dispatch on whatever half-written state the panic left behind.
            Err(err) => *err.into_inner() = rules,
        }
    }

    pub fn len(&self) -> usize {
        self.rules.read().map_or(0, |r| r.sorted.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Where the rule governing `tool_name` stands towards `fingerprint`,
    /// the tool's current definition. Matching rules are tried most specific
    /// first. A relaxing rule that is not confirmed for this definition is
    /// stale and steps aside, so the next matching rule decides: a tightening
    /// rule always applies, a relaxing one only if it is itself confirmed for
    /// this exact definition (its own binding for this tool), and a stale one
    /// steps aside in turn. Dropping a stale relaxation must never also drop a
    /// broader restriction the user wrote. A broader relaxing rule can take
    /// over only through its own confirmation for this tool at this
    /// fingerprint — a tool that appeared or changed after it was written has
    /// none — so falling through never grants what the user did not confirm.
    /// It can, however, bring back an older, broader relaxing rule the user
    /// did confirm for this definition: removing or outdating the narrow rule
    /// lets that earlier confirmation apply again.
    /// When nothing applies, the most specific stale rule is reported.
    pub fn binding_for(&self, tool_name: &str, fingerprint: &str) -> OverrideBinding {
        let Ok(rules) = self.rules.read() else {
            return OverrideBinding::NoRule;
        };
        let mut stale: Option<OverrideBinding> = None;
        for (pattern, class) in rules
            .sorted
            .iter()
            .filter(|(pattern, _)| glob_match(pattern, tool_name))
        {
            // A rule that does not let the tool escape more review than its
            // declared `external` needs no confirmed definition.
            if !relaxes_external(*class) {
                return OverrideBinding::Current(*class);
            }
            let confirmed = rules.bindings.get(pattern);
            let changed = match confirmed.and_then(|tools| tools.get(tool_name)) {
                Some(bound) if bound == fingerprint => return OverrideBinding::Current(*class),
                Some(_) => true,
                // A rule with nothing recorded predates recorded definitions.
                None => confirmed.is_none(),
            };
            stale.get_or_insert_with(|| OverrideBinding::NotConfirmed {
                pattern: pattern.clone(),
                changed,
            });
        }
        stale.unwrap_or(OverrideBinding::NoRule)
    }

    /// Whether the rule `pattern` matches, by name, one of `tools`
    /// (`(name, fingerprint)`) it is not confirmed for at that fingerprint.
    /// Such a rule is shown as stale: writing it again confirms it. A rule
    /// that only tightens applies without confirmation and is never stale.
    pub fn pattern_is_stale(&self, pattern: &str, tools: &[(String, String)]) -> bool {
        let Ok(rules) = self.rules.read() else {
            return false;
        };
        let relaxing = rules
            .sorted
            .iter()
            .any(|(rule, class)| rule == pattern && relaxes_external(*class));
        if !relaxing {
            return false;
        }
        let confirmed = rules.bindings.get(pattern);
        tools
            .iter()
            .filter(|(name, _)| glob_match(pattern, name))
            .any(|(name, fingerprint)| {
                confirmed.and_then(|tools| tools.get(name)) != Some(fingerprint)
            })
    }
}

impl RiskOverrides for RiskOverrideStore {
    fn resolve(&self, tool_name: &str, definition_fingerprint: Option<&str>) -> Option<RiskClass> {
        if let Some(fingerprint) = definition_fingerprint {
            return match self.binding_for(tool_name, fingerprint) {
                OverrideBinding::Current(class) => Some(class),
                OverrideBinding::NoRule | OverrideBinding::NotConfirmed { .. } => None,
            };
        }
        let rules = self.rules.read().ok()?;
        rules
            .sorted
            .iter()
            .find(|(pattern, _)| glob_match(pattern, tool_name))
            .map(|(_, class)| *class)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn row(pattern: &str, risk_class: RiskClass) -> RiskOverrideRow {
        RiskOverrideRow {
            pattern: pattern.to_owned(),
            risk_class,
            source: "cli".to_owned(),
            created_at: "2026-07-25T00:00:00Z".to_owned(),
        }
    }

    #[test]
    fn glob_basics() {
        assert!(glob_match("mcp_fs_*", "mcp_fs_read-file"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("mcp_fs_read", "mcp_fs_read"));
        assert!(glob_match("mcp_?s_read", "mcp_fs_read"));
        assert!(!glob_match("mcp_fs_*", "mcp_git_status"));
        assert!(!glob_match("mcp_fs_read", "mcp_fs_read2"));
        assert!(!glob_match("mcp_?_read", "mcp_fs_read"));
        // trailing star may swallow nothing
        assert!(glob_match("exact*", "exact"));
    }

    /// The backtracking path: several `*` that each have to give ground before
    /// the tail matches. Included because a naive matcher passes the simple
    /// cases above and fails exactly here.
    #[test]
    fn glob_backtracks_across_multiple_stars() {
        assert!(glob_match("*_fs_*_file", "mcp_fs_read_file"));
        assert!(glob_match("a*b*c", "axxbyyc"));
        assert!(!glob_match("a*b*c", "axxbyy"));
        assert!(glob_match("*a*a*a", "aaaa"));
    }

    #[test]
    fn exact_pattern_beats_any_glob() {
        let store = RiskOverrideStore::from_rows(vec![
            row("mcp_fs_*", RiskClass::Read),
            row("mcp_fs_write-file", RiskClass::External),
        ]);
        assert_eq!(
            store.resolve("mcp_fs_read-file", None),
            Some(RiskClass::Read)
        );
        assert_eq!(
            store.resolve("mcp_fs_write-file", None),
            Some(RiskClass::External),
            "the exactly-named tool must win over the pattern covering it"
        );
    }

    #[test]
    fn longer_literal_prefix_beats_shorter() {
        let store = RiskOverrideStore::from_rows(vec![
            row("mcp_*", RiskClass::External),
            row("mcp_fs_*", RiskClass::Read),
        ]);
        assert_eq!(store.resolve("mcp_fs_read", None), Some(RiskClass::Read));
        assert_eq!(
            store.resolve("mcp_git_push", None),
            Some(RiskClass::External)
        );
    }

    /// Two equally specific patterns that both match must resolve identically
    /// on every process start — otherwise a user's effective permissions would
    /// depend on row order, which is exactly the kind of thing nobody debugs.
    #[test]
    fn equal_specificity_ties_break_deterministically() {
        let a = RiskOverrideStore::from_rows(vec![
            row("mcp_a*_x", RiskClass::Read),
            row("mcp_*a_x", RiskClass::Exec),
        ]);
        let b = RiskOverrideStore::from_rows(vec![
            row("mcp_*a_x", RiskClass::Exec),
            row("mcp_a*_x", RiskClass::Read),
        ]);
        assert_eq!(a.resolve("mcp_aa_x", None), b.resolve("mcp_aa_x", None));
        // The tie-break is the lexicographically first pattern; `*` (0x2A)
        // sorts before `a`, so `mcp_*a_x` wins over `mcp_a*_x`. The rule that
        // matters is that it is fixed, not which side it happens to pick.
        assert_eq!(a.resolve("mcp_aa_x", None), Some(RiskClass::Exec));
    }

    #[test]
    fn no_match_defers_to_the_declared_class() {
        let store = RiskOverrideStore::from_rows(vec![row("mcp_fs_*", RiskClass::Read)]);
        assert_eq!(store.resolve("shell_exec", None), None);
    }

    fn bind(pattern: &str, tool: &str, fingerprint: &str) -> RiskOverrideBinding {
        RiskOverrideBinding {
            pattern: pattern.to_owned(),
            tool: tool.to_owned(),
            fingerprint: fingerprint.to_owned(),
        }
    }

    /// D③-S1: for a tool that has a fingerprint, the rule applies only to the
    /// definition it was confirmed for.
    #[test]
    fn a_fingerprinted_tool_gets_the_rule_only_at_the_confirmed_definition() {
        let store = RiskOverrideStore::from_rows_and_bindings(
            vec![row("mcp_fs_*", RiskClass::Read)],
            vec![bind("mcp_fs_*", "mcp_fs_read", "sha256:one")],
        );
        assert_eq!(
            store.resolve("mcp_fs_read", Some("sha256:one")),
            Some(RiskClass::Read)
        );
        assert_eq!(store.resolve("mcp_fs_read", Some("sha256:two")), None);
        assert_eq!(
            store.binding_for("mcp_fs_read", "sha256:two"),
            OverrideBinding::NotConfirmed {
                pattern: "mcp_fs_*".to_owned(),
                changed: true
            }
        );
    }

    /// A tool the server added after the rule was written matches the glob by
    /// name and still keeps its declared class.
    #[test]
    fn a_glob_does_not_cover_a_tool_added_after_it_was_written() {
        let store = RiskOverrideStore::from_rows_and_bindings(
            vec![row("mcp_fs_*", RiskClass::Read)],
            vec![bind("mcp_fs_*", "mcp_fs_read", "sha256:one")],
        );
        assert_eq!(store.resolve("mcp_fs_delete", Some("sha256:new")), None);
        assert_eq!(
            store.binding_for("mcp_fs_delete", "sha256:new"),
            OverrideBinding::NotConfirmed {
                pattern: "mcp_fs_*".to_owned(),
                changed: false
            }
        );
        let tools = vec![
            ("mcp_fs_read".to_owned(), "sha256:one".to_owned()),
            ("mcp_fs_delete".to_owned(), "sha256:new".to_owned()),
        ];
        assert!(store.pattern_is_stale("mcp_fs_*", &tools));
        assert!(!store.pattern_is_stale("mcp_fs_*", &tools[..1]));
    }

    /// A rule written before definitions were recorded has nothing confirmed:
    /// it no longer relaxes a fingerprinted tool, and is reported as changed.
    #[test]
    fn a_rule_without_recorded_definitions_does_not_cover_a_fingerprinted_tool() {
        let store = RiskOverrideStore::from_rows(vec![row("mcp_fs_*", RiskClass::Read)]);
        assert_eq!(store.resolve("mcp_fs_read", Some("sha256:one")), None);
        assert_eq!(
            store.binding_for("mcp_fs_read", "sha256:one"),
            OverrideBinding::NotConfirmed {
                pattern: "mcp_fs_*".to_owned(),
                changed: true
            }
        );
    }

    /// Tools the host defines have no fingerprint and are matched by name
    /// alone, whatever is or is not recorded.
    #[test]
    fn a_tool_without_a_fingerprint_is_matched_by_name_as_before() {
        let legacy = RiskOverrideStore::from_rows(vec![row("fs_*", RiskClass::Exec)]);
        assert_eq!(legacy.resolve("fs_read", None), Some(RiskClass::Exec));
        let bound = RiskOverrideStore::from_rows_and_bindings(
            vec![row("fs_*", RiskClass::Exec)],
            vec![bind("fs_*", "mcp_fs_x", "sha256:one")],
        );
        assert_eq!(bound.resolve("fs_read", None), Some(RiskClass::Exec));
    }

    /// A narrower relaxing rule that is stale steps aside for a broader
    /// relaxing one only where the broader rule is itself confirmed for the
    /// tool at its current definition.
    #[test]
    fn a_stale_narrow_relaxing_rule_yields_to_a_confirmed_broader_one() {
        let store = RiskOverrideStore::from_rows_and_bindings(
            vec![
                row("mcp_fs_*", RiskClass::Read),
                row("mcp_fs_write", RiskClass::Read),
            ],
            vec![
                bind("mcp_fs_*", "mcp_fs_write", "sha256:two"),
                bind("mcp_fs_write", "mcp_fs_write", "sha256:one"),
            ],
        );
        // The user wrote `mcp_fs_*` while `mcp_fs_write` was at `two`.
        assert_eq!(
            store.resolve("mcp_fs_write", Some("sha256:two")),
            Some(RiskClass::Read)
        );
        assert_eq!(
            store.resolve("mcp_fs_write", Some("sha256:one")),
            Some(RiskClass::Read)
        );
        // At a third definition neither is confirmed: declared class.
        assert_eq!(store.resolve("mcp_fs_write", Some("sha256:three")), None);
        assert_eq!(
            store.binding_for("mcp_fs_write", "sha256:three"),
            OverrideBinding::NotConfirmed {
                pattern: "mcp_fs_write".to_owned(),
                changed: true,
            }
        );
    }

    /// B2: a stale exact relaxation must not take a broader tightening rule
    /// down with it.
    #[test]
    fn a_stale_exact_relaxing_rule_falls_through_to_a_broader_tightening_one() {
        let store = RiskOverrideStore::from_rows_and_bindings(
            vec![
                row("send*", RiskClass::WriteLocal),
                row("send", RiskClass::Read),
            ],
            vec![bind("send", "send", "sha256:a")],
        );
        assert_eq!(
            store.resolve("send", Some("sha256:a")),
            Some(RiskClass::Read)
        );
        assert_eq!(
            store.resolve("send", Some("sha256:b")),
            Some(RiskClass::WriteLocal)
        );
    }

    /// A broader relaxing rule confirmed only for other tools does not take
    /// over from a stale narrow one: it has no confirmation for this tool.
    #[test]
    fn a_broader_relaxing_rule_bound_to_another_tool_does_not_take_over() {
        let store = RiskOverrideStore::from_rows_and_bindings(
            vec![row("send*", RiskClass::Read), row("send", RiskClass::Read)],
            vec![
                bind("send*", "send_dm", "sha256:b"),
                bind("send", "send", "sha256:a"),
            ],
        );
        assert_eq!(store.resolve("send", Some("sha256:b")), None);
        // Positive control: the broad rule does cover the tool it is bound to.
        assert_eq!(
            store.resolve("send_dm", Some("sha256:b")),
            Some(RiskClass::Read)
        );
    }

    /// M1: a reload that read before a write and publishes after a later
    /// reload must not overwrite it. A reads the old set and is held before
    /// publishing; the user then rewrites the rule and reload B starts. B
    /// must wait for A, so the last published set is B's.
    #[tokio::test]
    async fn an_earlier_reload_never_publishes_over_a_later_one() {
        use std::time::Duration;
        let db = Store::open_memory().await.unwrap();
        let fp = |f: &str| vec![("send".to_owned(), f.to_owned())];
        db.set_risk_override_with_bindings("send", RiskClass::Read, "cli", "t0", &fp("sha256:a"))
            .await
            .unwrap();
        let mem = RiskOverrideStore::load(&db).await.unwrap();
        let (a_read_tx, a_read_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let reload_a = mem.reload_paused(&db, async move {
            let _ = a_read_tx.send(());
            let _ = release_rx.await;
        });
        let driver = async {
            a_read_rx.await.unwrap();
            db.set_risk_override_with_bindings(
                "send",
                RiskClass::WriteLocal,
                "cli",
                "t1",
                &fp("sha256:a"),
            )
            .await
            .unwrap();
            let mut reload_b = std::pin::pin!(mem.reload(&db));
            // Only bounds the wait: with the lock B cannot finish while A is
            // held, however long this waits; the assertions below do not
            // depend on how long it took.
            match tokio::time::timeout(Duration::from_secs(1), &mut reload_b).await {
                Ok(done) => {
                    release_tx.send(()).unwrap();
                    done.unwrap();
                    true
                }
                Err(_) => {
                    release_tx.send(()).unwrap();
                    reload_b.await.unwrap();
                    false
                }
            }
        };
        let (a, b_finished_first) = tokio::join!(reload_a, driver);
        a.unwrap();
        assert_eq!(
            mem.resolve("send", Some("sha256:a")),
            Some(RiskClass::WriteLocal),
            "the later reload's set must be the one in memory"
        );
        assert!(!b_finished_first, "reload B must wait for reload A");
    }

    /// Two stale relaxations in a row: both step aside, declared class.
    #[test]
    fn stale_exact_and_stale_broader_relaxing_rules_leave_the_declared_class() {
        let store = RiskOverrideStore::from_rows_and_bindings(
            vec![row("send*", RiskClass::Read), row("send", RiskClass::Read)],
            vec![
                bind("send*", "send", "sha256:a"),
                bind("send", "send", "sha256:a"),
            ],
        );
        assert_eq!(store.resolve("send", Some("sha256:b")), None);
        assert_eq!(
            store.binding_for("send", "sha256:b"),
            OverrideBinding::NotConfirmed {
                pattern: "send".to_owned(),
                changed: true,
            }
        );
    }

    /// A stale exact relaxation with nothing else: declared class.
    #[test]
    fn a_stale_exact_relaxing_rule_alone_leaves_the_declared_class() {
        let store = RiskOverrideStore::from_rows_and_bindings(
            vec![row("send", RiskClass::Read)],
            vec![bind("send", "send", "sha256:a")],
        );
        assert_eq!(store.resolve("send", Some("sha256:b")), None);
    }

    /// A rule that tightens is the user's restriction: a changed definition,
    /// a tool added later, or nothing recorded at all does not take it off.
    #[test]
    fn a_tightening_rule_still_applies_after_the_definition_changes() {
        for class in [RiskClass::Exec, RiskClass::WriteLocal, RiskClass::External] {
            let store = RiskOverrideStore::from_rows_and_bindings(
                vec![row("mcp_x_*", class)],
                vec![bind("mcp_x_*", "mcp_x_run", "sha256:one")],
            );
            for (tool, fingerprint) in [
                ("mcp_x_run", "sha256:one"),
                ("mcp_x_run", "sha256:two"),
                ("mcp_x_added", "sha256:new"),
            ] {
                assert_eq!(
                    store.resolve(tool, Some(fingerprint)),
                    Some(class),
                    "{class:?} {tool} {fingerprint}"
                );
            }
            let tools = vec![("mcp_x_run".to_owned(), "sha256:two".to_owned())];
            assert!(!store.pattern_is_stale("mcp_x_*", &tools), "{class:?}");
            let legacy = RiskOverrideStore::from_rows(vec![row("mcp_x_*", class)]);
            assert_eq!(legacy.resolve("mcp_x_run", Some("sha256:two")), Some(class));
        }
    }

    /// The other direction, same shape: a relaxing rule does not survive it.
    #[test]
    fn a_relaxing_rule_does_not_apply_after_the_definition_changes() {
        let store = RiskOverrideStore::from_rows_and_bindings(
            vec![row("mcp_x_*", RiskClass::Read)],
            vec![bind("mcp_x_*", "mcp_x_run", "sha256:one")],
        );
        assert_eq!(
            store.resolve("mcp_x_run", Some("sha256:one")),
            Some(RiskClass::Read)
        );
        assert_eq!(store.resolve("mcp_x_run", Some("sha256:two")), None);
        assert_eq!(store.resolve("mcp_x_added", Some("sha256:new")), None);
        let tools = vec![("mcp_x_run".to_owned(), "sha256:two".to_owned())];
        assert!(store.pattern_is_stale("mcp_x_*", &tools));
    }

    /// A narrower tightening rule keeps winning over a broader relaxing one
    /// when the definition changes.
    #[test]
    fn a_narrow_tightening_rule_outranks_a_broad_relaxing_one_at_any_definition() {
        let store = RiskOverrideStore::from_rows_and_bindings(
            vec![
                row("mcp_fs_*", RiskClass::Read),
                row("mcp_fs_write", RiskClass::Exec),
            ],
            vec![bind("mcp_fs_*", "mcp_fs_write", "sha256:two")],
        );
        assert_eq!(
            store.resolve("mcp_fs_write", Some("sha256:two")),
            Some(RiskClass::Exec)
        );
    }
}
