//! Declared module operations (COMPONENT-SPEC-v1 甲.6 #8).
//!
//! A module that the kernel proxies may list the `method + path` pairs it
//! serves to shells. Declaring the list makes the namespace closed: the kernel
//! answers anything else with 404 `operation_not_declared`. Each entry says
//! which assurance level a call needs (`read`, `write`, `confirm`). A module
//! that omits the list keeps today's open namespace.
//!
//! Same shape as [`crate::tool`]: a raw wire type collected with
//! `deny_unknown_fields`, and a validated type with private fields that only
//! [`validate_operations`] produces.

use serde::Deserialize;

use crate::DomainError;
use crate::path_segment::{canonical_segments, segment_key};

/// The first kernel protocol that reads `operations`. A manifest that declares
/// the list must require at least this, so an older kernel refuses it as
/// "kernel too old" rather than as an unknown field.
pub const OPERATIONS_PROTOCOL: u32 = 5;

/// Longest `summary`, in characters.
pub const SUMMARY_MAX_CHARS: usize = 120;

/// Longest `path`, in bytes.
const PATH_MAX_BYTES: usize = 256;

/// The first path segment the kernel keeps for itself (`/_a24/...`).
const RESERVED_SEGMENT: &str = "_a24";

/// Wire shape of one `operations[]` entry.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawOperation {
    name: String,
    method: String,
    path: String,
    access: String,
    #[serde(default)]
    summary: Option<String>,
}

/// What a call to one declared operation needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationAccess {
    /// Everyday. A first-party shell may call it directly.
    Read,
    /// Everyday. A first-party shell needs the module delegation.
    Write,
    /// Elevated. Every call needs a presence confirmation.
    Confirm,
}

impl OperationAccess {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Confirm => "confirm",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "read" => Self::Read,
            "write" => Self::Write,
            "confirm" => Self::Confirm,
            _ => return None,
        })
    }
}

/// One declared operation, VALIDATED.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleOperation {
    name: String,
    method: String,
    path: String,
    access: OperationAccess,
    summary: Option<String>,
}

impl ModuleOperation {
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Upper-case HTTP method.
    #[must_use]
    pub fn method(&self) -> &str {
        &self.method
    }

    /// Relative to the module's `route_namespace`, starting with `/`.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    #[must_use]
    pub fn access(&self) -> OperationAccess {
        self.access
    }

    #[must_use]
    pub fn summary(&self) -> Option<&str> {
        self.summary.as_deref()
    }

    /// The wire view `GET /api/v1/os` returns.
    #[must_use]
    pub fn view(&self) -> agent24_protocol::types::ModuleOperation {
        agent24_protocol::types::ModuleOperation {
            name: self.name.clone(),
            method: self.method.clone(),
            path: self.path.clone(),
            access: self.access.as_str().to_owned(),
            summary: self.summary.clone(),
        }
    }

    /// Literal segments matched, when `method` and the request's canonical
    /// segments match this entry. HEAD matches a GET entry. `{param}` matches
    /// exactly one segment. A literal matches by [`segment_key`], ASCII
    /// case-insensitively: the route a lenient module would serve.
    fn score(&self, method: &str, have: &[String]) -> Option<usize> {
        let method_ok = self.method == method || (method == "HEAD" && self.method == "GET");
        if !method_ok {
            return None;
        }
        let want = declared_segments(&self.path);
        if want.len() != have.len() {
            return None;
        }
        let mut literal = 0;
        for (w, h) in want.iter().zip(have) {
            if is_param(w) {
                continue;
            }
            if !literal_eq(w, h) {
                return None;
            }
            literal += 1;
        }
        Some(literal)
    }
}

fn declared_segments(path: &str) -> Vec<&str> {
    path.split('/')
        .filter(|segment| !segment.is_empty())
        .collect()
}

fn literal_eq(a: &str, b: &str) -> bool {
    segment_key(a).eq_ignore_ascii_case(segment_key(b))
}

/// The entry a request matches: the one with the most literal segments, so
/// `/items/archived` wins over `/items/{id}`. `relative` is the raw request
/// path with the namespace removed (empty means `/`). It is read the way the
/// proxy reads it ([`canonical_segments`]): decoded, so `/items/%70urge`
/// is `/items/purge`; a path the proxy refuses matches nothing. Validation
/// refuses two entries that could tie, so the pick never depends on order.
#[must_use]
pub fn find_operation<'a>(
    operations: &'a [ModuleOperation],
    method: &str,
    relative: &str,
) -> Option<&'a ModuleOperation> {
    let have = canonical_segments(relative)?;
    operations
        .iter()
        .filter_map(|op| op.score(method, &have).map(|score| (score, op)))
        .max_by_key(|(score, _)| *score)
        .map(|(_, op)| op)
}

/// Whether `relative` starts with the kernel's reserved `/_a24` segment, read
/// the way the proxy reads it (decoded, case-insensitive).
#[must_use]
pub fn is_reserved_path(relative: &str) -> bool {
    canonical_segments(relative)
        .and_then(|segments| segments.into_iter().next())
        .is_some_and(|first| segment_key(&first).eq_ignore_ascii_case(RESERVED_SEGMENT))
}

/// When some path matches both entries (same method, same segment count,
/// every segment equal or a `{param}` on at least one side): the number of
/// literal segments of each.
fn overlap(a: &ModuleOperation, b: &ModuleOperation) -> Option<(usize, usize)> {
    let (wa, wb) = (declared_segments(&a.path), declared_segments(&b.path));
    let compatible = a.method == b.method
        && wa.len() == wb.len()
        && wa
            .iter()
            .zip(&wb)
            .all(|(x, y)| is_param(x) || is_param(y) || literal_eq(x, y));
    let literals = |w: &[&str]| w.iter().filter(|x| !is_param(x)).count();
    compatible.then(|| (literals(&wa), literals(&wb)))
}

/// Two entries that some path matches with the same number of literal
/// segments: which one wins would depend on their order.
fn tie(a: &ModuleOperation, b: &ModuleOperation) -> bool {
    overlap(a, b).is_some_and(|(la, lb)| la == lb)
}

fn rank(access: OperationAccess) -> u8 {
    match access {
        OperationAccess::Read => 0,
        OperationAccess::Write => 1,
        OperationAccess::Confirm => 2,
    }
}

/// Of two overlapping entries, the more specific one (more literal segments)
/// needs less than the `{param}` entry it overlaps. The kernel judges the
/// path decoded and folded (`/files/%74mp`, `/files/tmp;x` are `/files/tmp`)
/// but forwards it raw, so a module that folds differently may serve such a
/// request from the `{param}` route: the wider entry's level must hold.
/// Returns `(specific, wider)`.
fn weaker_specific<'a>(
    a: &'a ModuleOperation,
    b: &'a ModuleOperation,
) -> Option<(&'a ModuleOperation, &'a ModuleOperation)> {
    let (la, lb) = overlap(a, b)?;
    let (specific, wider) = match la.cmp(&lb) {
        std::cmp::Ordering::Greater => (a, b),
        std::cmp::Ordering::Less => (b, a),
        std::cmp::Ordering::Equal => return None,
    };
    (rank(specific.access) < rank(wider.access)).then_some((specific, wider))
}

fn is_param(segment: &str) -> bool {
    segment
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
        .is_some_and(|name| {
            let mut chars = name.chars();
            chars
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
                && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && name.len() <= 64
        && chars
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'))
}

fn literal_segment(segment: &str) -> bool {
    // All dots (`.`, `..`, `...`): the proxy refuses `.`/`..`, and any of
    // them folds to empty under `segment_key`, so no request could match.
    !segment_key(segment).is_empty()
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~'))
}

fn path_error(path: &str) -> Option<String> {
    if path.len() > PATH_MAX_BYTES {
        return Some(format!("is longer than {PATH_MAX_BYTES} bytes"));
    }
    let Some(rest) = path.strip_prefix('/') else {
        return Some("must start with /".to_owned());
    };
    if is_reserved_path(path) {
        return Some(format!(
            "may not be under /{RESERVED_SEGMENT}, the kernel's own prefix"
        ));
    }
    if rest.is_empty() {
        return None;
    }
    for segment in rest.split('/') {
        if !(is_param(segment) || literal_segment(segment)) {
            return Some(format!(
                "has segment {segment:?}; a segment is {{param}} ([a-z_][a-z0-9_]*) or \
                 non-empty [A-Za-z0-9._~-], not only dots"
            ));
        }
    }
    None
}

/// Validate every entry. All or nothing: one bad entry refuses the manifest.
pub fn validate_operations(raw: Vec<RawOperation>) -> Result<Vec<ModuleOperation>, DomainError> {
    let bad = |message: String| DomainError::Manifest(format!("operations: {message}"));
    if raw.is_empty() {
        return Err(bad(
            "the list is empty; omit the key to keep the namespace open".to_owned(),
        ));
    }
    let mut names = std::collections::BTreeSet::new();
    let mut shapes = std::collections::BTreeSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        if !valid_name(&entry.name) {
            return Err(bad(format!(
                "name {:?} is not valid (expected [a-z][a-z0-9_.-]{{0,63}})",
                entry.name
            )));
        }
        if !names.insert(entry.name.clone()) {
            return Err(bad(format!("name {:?} is declared twice", entry.name)));
        }
        if !matches!(
            entry.method.as_str(),
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE"
        ) {
            return Err(bad(format!(
                "{}: method {:?} is not one of GET, POST, PUT, PATCH, DELETE",
                entry.name, entry.method
            )));
        }
        if let Some(why) = path_error(&entry.path) {
            return Err(bad(format!("{}: path {:?} {why}", entry.name, entry.path)));
        }
        // `{id}` and `{key}` in the same place are the same route.
        let shape: String = entry
            .path
            .split('/')
            .map(|segment| if is_param(segment) { "{}" } else { segment })
            .collect::<Vec<_>>()
            .join("/");
        if !shapes.insert((entry.method.clone(), shape)) {
            return Err(bad(format!(
                "{}: {} {} repeats another entry's method and path",
                entry.name, entry.method, entry.path
            )));
        }
        let Some(access) = OperationAccess::parse(&entry.access) else {
            return Err(bad(format!(
                "{}: access {:?} is not one of read, write, confirm",
                entry.name, entry.access
            )));
        };
        if let Some(summary) = entry.summary.as_deref()
            && (summary.trim().is_empty()
                || summary.chars().count() > SUMMARY_MAX_CHARS
                || summary.chars().any(char::is_control))
        {
            return Err(bad(format!(
                "{}: summary must be 1-{SUMMARY_MAX_CHARS} characters with no control characters",
                entry.name
            )));
        }
        if access == OperationAccess::Confirm && entry.summary.is_none() {
            return Err(bad(format!(
                "{}: access confirm requires a summary (shown in the confirmation dialog)",
                entry.name
            )));
        }
        let op = ModuleOperation {
            name: entry.name,
            method: entry.method,
            path: entry.path,
            access,
            summary: entry.summary,
        };
        if let Some(other) = out.iter().find(|other| tie(other, &op)) {
            return Err(bad(format!(
                "{} and {} can match the same path with equal weight ({} {} / {}); \
                 make one path more specific",
                other.name, op.name, op.method, other.path, op.path
            )));
        }
        if let Some((specific, wider)) = out.iter().find_map(|other| weaker_specific(other, &op)) {
            return Err(bad(format!(
                "{} ({} {}, {}) is more specific than {} ({}, {}) but needs less; \
                 a more specific path may not have a lower access than the {{param}} \
                 path it overlaps",
                specific.name,
                specific.method,
                specific.path,
                specific.access.as_str(),
                wider.name,
                wider.path,
                wider.access.as_str()
            )));
        }
        out.push(op);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn raw(
        name: &str,
        method: &str,
        path: &str,
        access: &str,
        summary: Option<&str>,
    ) -> RawOperation {
        RawOperation {
            name: name.into(),
            method: method.into(),
            path: path.into(),
            access: access.into(),
            summary: summary.map(Into::into),
        }
    }

    fn err(list: Vec<RawOperation>) -> String {
        validate_operations(list).unwrap_err().to_string()
    }

    #[test]
    fn param_matches_exactly_one_segment() {
        let ops = validate_operations(vec![
            raw("notes.get", "GET", "/notes/{id}", "read", None),
            raw("notes.archived", "GET", "/notes/archived", "read", None),
            raw("root", "GET", "/", "read", None),
        ])
        .unwrap();
        let find = |m: &str, p: &str| find_operation(&ops, m, p).map(ModuleOperation::name);
        assert_eq!(find("GET", "/notes/7"), Some("notes.get"));
        assert_eq!(find("HEAD", "/notes/7"), Some("notes.get"));
        assert_eq!(find("GET", "/notes/archived"), Some("notes.archived"));
        assert_eq!(find("GET", "/notes/7/8"), None, "a param does not cross /");
        assert_eq!(find("GET", "/notes/"), None, "an empty segment is dropped");
        assert_eq!(find("GET", "/notes"), None);
        assert_eq!(find("POST", "/notes/7"), None);
        assert_eq!(find("GET", ""), Some("root"));
        assert_eq!(find("GET", "/"), Some("root"));
    }

    #[test]
    fn invalid_entries_are_refused() {
        let ok = || raw("notes.list", "GET", "/notes", "read", None);
        for (list, needle) in [
            (
                vec![raw("Notes", "GET", "/n", "read", None)],
                "name \"Notes\"",
            ),
            (vec![raw("1n", "GET", "/n", "read", None)], "is not valid"),
            (
                vec![ok(), raw("notes.list", "GET", "/m", "read", None)],
                "declared twice",
            ),
            (
                vec![ok(), raw("b", "GET", "/notes", "write", None)],
                "repeats",
            ),
            (
                vec![
                    raw("a", "GET", "/n/{id}", "read", None),
                    raw("b", "GET", "/n/{key}", "read", None),
                ],
                "repeats",
            ),
            (vec![raw("a", "GET", "/_a24/x", "read", None)], "/_a24"),
            (vec![raw("a", "GET", "/_a24", "read", None)], "/_a24"),
            (
                vec![raw("a", "GET", "n", "read", None)],
                "must start with /",
            ),
            (vec![raw("a", "GET", "/n//m", "read", None)], "segment"),
            (vec![raw("a", "GET", "/n/..", "read", None)], "segment"),
            (vec![raw("a", "GET", "/n/{Id}", "read", None)], "segment"),
            (vec![raw("a", "TRACE", "/n", "read", None)], "method"),
            (vec![raw("a", "GET", "/n", "admin", None)], "access"),
            (
                vec![raw("a", "POST", "/n", "confirm", None)],
                "requires a summary",
            ),
            (
                vec![raw("a", "POST", "/n", "confirm", Some("x\ny"))],
                "summary",
            ),
            (
                vec![raw("a", "POST", "/n", "confirm", Some(&"x".repeat(121)))],
                "summary",
            ),
            (vec![], "empty"),
        ] {
            let message = err(list);
            assert!(message.contains(needle), "{needle}: {message}");
        }
    }

    /// B1: segments are read decoded, the way the proxy reads them.
    #[test]
    fn request_segments_are_decoded_before_matching() {
        let ops = validate_operations(vec![
            raw("items.delete", "DELETE", "/items/{id}", "write", None),
            raw(
                "items.purge",
                "DELETE",
                "/items/purge",
                "confirm",
                Some("purge"),
            ),
            raw("items.tag", "PUT", "/items/{id}/tags/{tag}", "write", None),
        ])
        .unwrap();
        let find = |m: &str, p: &str| find_operation(&ops, m, p).map(ModuleOperation::name);
        for path in [
            "/items/purge",
            "/items/%70urge", // lower-case hex
            "/items/%50URGE", // upper-case hex, upper-case letters
            "/items/%70%75rge",
            "/items/%2570urge", // nested once
            "/items/pur%67e",   // an encoded unreserved character mid-segment
            "/items/purge;x=1",
            "/items/purge.",
            "/items//purge/",
        ] {
            assert_eq!(find("DELETE", path), Some("items.purge"), "{path}");
        }
        assert_eq!(find("DELETE", "/items/7"), Some("items.delete"));
        // An encoded character inside a `{param}` is still one segment.
        assert_eq!(find("PUT", "/items/a%20b/tags/x%2Dy"), Some("items.tag"));
        assert_eq!(
            find("PUT", "/items/a%2Fb/tags/x"),
            None,
            "an encoded slash is refused"
        );
        // What the proxy refuses matches nothing, not `{id}`.
        for path in [
            "/items/%zz",
            "/items/%2e%2e",
            "/items/..",
            "/items/a%5Cb",
            "/items/%00",
        ] {
            assert_eq!(find("DELETE", path), None, "{path}");
        }
    }

    /// N1: two entries that could tie on some path are refused by name.
    #[test]
    fn entries_that_could_tie_are_refused() {
        for (a, b) in [
            ("/a/{x}", "/{y}/b"),
            ("/items/Purge", "/items/purge"),
            ("/{x}/{y}/c", "/a/{z}/{w}"),
        ] {
            let message = err(vec![
                raw("first", "GET", a, "read", None),
                raw("second", "GET", b, "confirm", Some("s")),
            ]);
            assert!(
                message.contains("first and second can match the same path"),
                "{a} {b}: {message}"
            );
        }
        // Not a tie: more literal segments wins, other method, other length.
        for (ma, a, mb, b) in [
            ("GET", "/items/{id}", "GET", "/items/archived"),
            ("GET", "/a/{x}", "POST", "/{y}/b"),
            ("GET", "/a/{x}", "GET", "/a/{x}/{y}"),
            ("GET", "/a/b", "GET", "/a/c"),
        ] {
            validate_operations(vec![
                raw("first", ma, a, "read", None),
                raw("second", mb, b, "read", None),
            ])
            .unwrap();
        }
    }

    /// F1: a more specific entry may not need less than the `{param}` entry
    /// it overlaps — the module may serve a folded spelling from the wider one.
    #[test]
    fn a_specific_path_may_not_be_weaker_than_the_param_path_it_overlaps() {
        let entry = |name: &str, path: &str, access: &str| {
            let summary = (access == "confirm").then_some("s");
            raw(name, "DELETE", path, access, summary)
        };
        for (wide, narrow, order_wide_first) in [
            ("confirm", "write", true),
            ("confirm", "read", false),
            ("write", "read", true),
        ] {
            let (w, n) = (
                entry("files.any", "/files/{name}", wide),
                entry("files.tmp", "/files/tmp", narrow),
            );
            let list = if order_wide_first {
                vec![w, n]
            } else {
                vec![n, w]
            };
            let message = err(list);
            assert!(
                message.contains("files.tmp (DELETE /files/tmp, ")
                    && message.contains("more specific than files.any")
                    && message.contains("may not have a lower access"),
                "{wide}/{narrow}: {message}"
            );
        }
        // Two params deep, still overlapping.
        let message = err(vec![
            entry("a", "/x/{p}/{q}", "confirm"),
            entry("b", "/x/y/{q}", "write"),
        ]);
        assert!(
            message.contains("b (DELETE /x/y/{q}, write) is more specific than a"),
            "{message}"
        );
        // Allowed: the specific one is stronger or equal; or they never overlap.
        for (wide, narrow, other_path) in [
            ("write", "confirm", "/files/tmp"),
            ("read", "write", "/files/tmp"),
            ("write", "write", "/files/tmp"),
            ("confirm", "confirm", "/files/tmp"),
            ("confirm", "read", "/files/tmp/x"),
            ("confirm", "read", "/other/tmp"),
        ] {
            validate_operations(vec![
                entry("files.any", "/files/{name}", wide),
                entry("files.tmp", other_path, narrow),
            ])
            .unwrap_or_else(|e| panic!("{wide}/{narrow} {other_path}: {e}"));
        }
        // Another method never overlaps.
        validate_operations(vec![
            entry("files.any", "/files/{name}", "confirm"),
            raw("files.get", "GET", "/files/tmp", "read", None),
        ])
        .unwrap();
    }

    /// Nit: a literal segment made only of dots folds to empty; nothing
    /// could match it.
    #[test]
    fn an_all_dot_segment_is_refused() {
        for path in ["/.", "/..", "/...", "/a/....", "/a/.../b"] {
            let message = err(vec![raw("a", "GET", path, "read", None)]);
            assert!(message.contains("not only dots"), "{path}: {message}");
        }
        validate_operations(vec![raw("a", "GET", "/a.b/.c/d.", "read", None)]).unwrap();
    }

    #[test]
    fn reserved_path_is_first_segment_only() {
        assert!(is_reserved_path("/_a24"));
        assert!(is_reserved_path("/_a24/scheduler/fired"));
        assert!(!is_reserved_path("/x/_a24"));
        assert!(!is_reserved_path("/_a24x"));
        assert!(is_reserved_path("/%5Fa24/x"), "decoded like the proxy");
        assert!(is_reserved_path("/_A24"));
    }

    const BASE: &str = "name: notes\nversion: \"0.1.0\"\nroute_namespace: /api/v1/notes\n\
        event_module: notes\ndata_dir: ~/.agent24/os/notes/\nkernel_capabilities: []\n\
        impl_kind: out_of_process_provider\nspawn:\n  command: bin/notes\n";
    const OPS: &str =
        "operations:\n  - {name: notes.list, method: GET, path: /notes, access: read}\n";

    #[test]
    fn a_manifest_with_operations_must_require_protocol_5() {
        for min in ["", "min_daemon_protocol: 4\n"] {
            let message = crate::DomainOsManifest::from_yaml(&format!("{BASE}{min}{OPS}"))
                .unwrap_err()
                .to_string();
            assert!(
                message.contains("operations requires min_daemon_protocol >= 5"),
                "{message}"
            );
        }
        let ok =
            crate::DomainOsManifest::from_yaml(&format!("{BASE}min_daemon_protocol: 5\n{OPS}"))
                .unwrap();
        assert_eq!(ok.operations().unwrap()[0].name(), "notes.list");
        // Omitted: the namespace stays open.
        assert!(
            crate::DomainOsManifest::from_yaml(BASE)
                .unwrap()
                .operations()
                .is_none()
        );
        // A bad entry refuses the whole manifest.
        let message = crate::DomainOsManifest::from_yaml(&format!(
            "{BASE}min_daemon_protocol: 5\n{OPS}  - {{name: x, method: GET, path: /_a24/y, access: read}}\n"
        ))
        .unwrap_err()
        .to_string();
        assert!(message.contains("/_a24"), "{message}");
    }
}
