//! Deterministic redaction for text that may leave the machine.
//!
//! The engine is small; the rules are data. A rule pack is a JSON file of
//! regex rules (`packs/base.json` is built in, more load from a directory).
//! A pack can only add rules: redaction grows, it never shrinks.
//!
//! How a scan works:
//! - Every rule makes its own pass over the whole text, so no rule can hide
//!   text from another.
//! - Overlapping hits become one span, whose category is that of the earliest
//!   rule among them.
//! - A hit made of placeholders alone is dropped, so redacted text scans clean.
//!
//! Rules marked `post_scan_only` add review hits to [`Engine::post_scan`]
//! without changing automatic replacements or the fixed-point check.
//!
//! Offsets are byte offsets into the UTF-8 text. The `regex` crate matches in
//! linear time, so a rule cannot blow up on a hostile input.

mod pack;
mod validators;

use std::collections::BTreeMap;
use std::sync::OnceLock;

use regex::Regex;

pub use pack::LoadReport;

/// The longest input taken, in UTF-16 code units (the desktop's unit and limit).
pub const MAX_REDACT_INPUT: usize = 512 * 1024;

/// `redact` scans its own output again until it is clean: a placeholder
/// changes the character before the text that follows it, so each of N hits
/// glued together shows only once the one before it is gone. After this many
/// rounds with hits still found, `redact` fails rather than return the text.
const MAX_PASSES: usize = 32;
const MARK_OPEN: &str = "〔已脱敏·";
const MARK_CLOSE: &str = "〕";
/// Quotes and closing punctuation that a redacted value may keep around its placeholder.
const NEUTRAL: &[char] = &[
    ',', ';', '.', ':', ')', ']', '}', '"', '\'', '`', '，', '。', '；', '）',
];

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RedactError {
    #[error("input is {len} UTF-16 units long, over the limit of {MAX_REDACT_INPUT}")]
    TooLong { len: usize },
    #[error("still not clean after {MAX_PASSES} rounds of redaction; nothing is returned")]
    NotConverged,
    #[error("rule pack {pack}: {reason}")]
    InvalidPack { pack: String, reason: String },
    #[error(
        "rule pack {pack}: rule id {rule} is already taken; a pack can add rules, not replace them"
    )]
    RuleConflict { pack: String, rule: String },
    #[error("rule pack {pack}: its own rules do not redact its case {case}")]
    CaseFailed { pack: String, case: usize },
}

/// One redacted span, `[start, end)` in bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub category: String,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, Copy)]
struct Span {
    rank: usize,
    start: usize,
    end: usize,
}

#[derive(Debug, Clone)]
struct Rule {
    id: String,
    category: String,
    /// The category's placeholder.
    mark: String,
    /// The hit is the group named `hit` (a pattern without one is wrapped in
    /// it). A match where `hit` took no part is skipped over. The next search
    /// starts at the group named `resume` when there is one, so a hit that
    /// begins inside this one and runs past it is still found.
    re: Regex,
    /// Set when the rule has `not_before`: `re` then opens with the one
    /// character before the hit, and this is the same pattern for a hit at
    /// the very start of the text, where there is no such character.
    at_start: Option<Regex>,
    validator: Option<validators::Validator>,
    post_scan_only: bool,
}

/// A rule table: the base pack, plus any packs added to it. The only way to
/// one is [`Engine::base`], so no engine is without the base rules:
///
/// ```compile_fail
/// let engine = agent24_redact::Engine::default();
/// ```
#[derive(Debug, Clone)]
pub struct Engine {
    rules: Vec<Rule>,
    /// Category to the label its placeholder shows.
    labels: BTreeMap<String, String>,
    /// The base pack's pattern fragments, which later packs may use.
    defs: BTreeMap<String, String>,
    packs: Vec<(String, u32)>,
    /// Matches every complete placeholder.
    marks: Option<Regex>,
}

/// Redacts with the built-in base pack. Returns the redacted text and the
/// spans of `text` that were replaced.
pub fn redact(text: &str) -> Result<(String, Vec<Hit>), RedactError> {
    shared_base()?.redact(text)
}

/// Finds what the built-in base pack would redact in `text`.
pub fn scan(text: &str) -> Result<Vec<Hit>, RedactError> {
    shared_base()?.scan(text)
}

fn shared_base() -> Result<&'static Engine, RedactError> {
    static BASE: OnceLock<Result<Engine, RedactError>> = OnceLock::new();
    BASE.get_or_init(Engine::base)
        .as_ref()
        .map_err(Clone::clone)
}

impl Engine {
    /// `(pack_id, version)` of every pack in the table, the base pack first.
    pub fn packs(&self) -> &[(String, u32)] {
        &self.packs
    }

    pub fn placeholder(&self, category: &str) -> Option<String> {
        self.labels.get(category).map(|label| placeholder(label))
    }

    pub fn scan(&self, text: &str) -> Result<Vec<Hit>, RedactError> {
        check_length(text)?;
        Ok(self.hits(&self.find(text)))
    }

    /// Includes wider matches for review that are left intact by `redact`.
    pub fn post_scan(&self, text: &str) -> Result<Vec<Hit>, RedactError> {
        check_length(text)?;
        Ok(self.hits(&merge(self.find_raw(text, true))))
    }

    /// The hits are spans of `text`: replacing each with its category's
    /// placeholder gives the returned text, in which a scan finds nothing.
    /// When that cannot be reached, this is an error and no text is returned.
    pub fn redact(&self, text: &str) -> Result<(String, Vec<Hit>), RedactError> {
        check_length(text)?;
        let mut spans: Vec<Span> = Vec::new();
        let mut out = text.to_owned();
        for pass in 0.. {
            let found = self.find(&out);
            if found.is_empty() {
                return Ok((out, self.hits(&spans)));
            }
            if pass == MAX_PASSES {
                return Err(RedactError::NotConverged);
            }
            // What a later pass finds is in the redacted text: map it back.
            // `marks` is where each span's placeholder lies in `out`.
            let mut ends = (0, 0);
            let marks: Vec<(usize, usize)> = spans
                .iter()
                .map(|span| {
                    let start = ends.0 + (span.start - ends.1);
                    ends = (start + self.rules[span.rank].mark.len(), span.end);
                    (start, ends.0)
                })
                .collect();
            let mapped: Vec<Span> = found
                .iter()
                .map(|f| Span {
                    rank: f.rank,
                    start: input_offset(&spans, &marks, f.start, false),
                    end: input_offset(&spans, &marks, f.end, true),
                })
                .collect();
            spans = merge(spans.into_iter().chain(mapped).collect());
            out = self.replace(text, &spans);
        }
        Err(RedactError::NotConverged)
    }

    fn hits(&self, spans: &[Span]) -> Vec<Hit> {
        spans
            .iter()
            .map(|s| Hit {
                category: self.rules[s.rank].category.clone(),
                start: s.start,
                end: s.end,
            })
            .collect()
    }

    fn replace(&self, text: &str, spans: &[Span]) -> String {
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0;
        for span in spans {
            out.push_str(&text[cursor..span.start]);
            out.push_str(&self.rules[span.rank].mark);
            cursor = span.end;
        }
        out + &text[cursor..]
    }

    fn find(&self, text: &str) -> Vec<Span> {
        merge(self.find_raw(text, false))
    }

    /// Every rule's hits, not yet joined.
    fn find_raw(&self, text: &str, post_scan: bool) -> Vec<Span> {
        let marks: Vec<(usize, usize)> = self
            .marks
            .iter()
            .flat_map(|re| re.find_iter(text))
            .map(|m| (m.start(), m.end()))
            .collect();
        let mut memo = validators::Memo::default();
        let mut raw = Vec::new();
        for (rank, rule) in self.rules.iter().enumerate() {
            if rule.post_scan_only && !post_scan {
                continue;
            }
            // Reports the hit of one match; returns the earliest start of the next hit.
            let mut take = |caps: &regex::Captures| {
                let Some(hit) = caps.name("hit") else {
                    return caps.get(0).map_or(0, |whole| whole.end());
                };
                let checked = rule
                    .validator
                    .map_or(Some(hit.end()), |check| check(text, hit.range(), &mut memo));
                let Some(end) = checked else {
                    return next_char(text, hit.start());
                };
                if end > hit.start() && !only_marks(text, &marks, hit.start(), end) {
                    raw.push(Span {
                        rank,
                        start: hit.start(),
                        end,
                    });
                }
                caps.name("resume").map_or(end, |m| m.start())
            };
            // With `not_before`, `re` takes the character before the hit, so a
            // search for hits from `floor` on starts one character back: that
            // character is read as it stands in the text, hit or not.
            let back = |floor: usize| match rule.at_start {
                Some(_) => prev_char(text, floor),
                None => floor,
            };
            let mut at = 0;
            if let Some(caps) = rule.at_start.as_ref().and_then(|re| re.captures(text)) {
                at = back(take(&caps));
            }
            while at <= text.len() {
                let Some(caps) = rule.re.captures_at(text, at) else {
                    break;
                };
                let start = caps.get(0).map_or(at, |whole| whole.start());
                at = back(take(&caps)).max(next_char(text, start));
            }
        }
        raw
    }
}

/// Where offset `at` of the redacted text lies in the input. Inside a
/// placeholder it is the start of the span it stands for, or the end.
fn input_offset(spans: &[Span], marks: &[(usize, usize)], at: usize, is_end: bool) -> usize {
    let next = marks.partition_point(|&(_, end)| if is_end { end < at } else { end <= at });
    match (spans.get(next), marks.get(next)) {
        (Some(span), Some(&(start, _))) if start < at || (!is_end && start == at) => {
            if is_end {
                span.end
            } else {
                span.start
            }
        }
        _ if next == 0 => at,
        _ => spans[next - 1].end + (at - marks[next - 1].1),
    }
}

fn placeholder(label: &str) -> String {
    format!("{MARK_OPEN}{label}{MARK_CLOSE}")
}

fn check_length(text: &str) -> Result<(), RedactError> {
    let len = text.encode_utf16().count();
    if len > MAX_REDACT_INPUT {
        Err(RedactError::TooLong { len })
    } else {
        Ok(())
    }
}

/// The offset after the character at `at`; past the end when there is none.
fn next_char(text: &str, at: usize) -> usize {
    let c = text.get(at..).and_then(|rest| rest.chars().next());
    at + c.map_or(1, char::len_utf8)
}

/// The offset of the character before `at`; `at` itself when it is past the end.
fn prev_char(text: &str, at: usize) -> usize {
    let Some(head) = text.get(..at) else {
        return at;
    };
    head.char_indices().next_back().map_or(0, |(i, _)| i)
}

/// Joins overlapping spans; the joined span keeps the earliest rule's rank.
fn merge(mut raw: Vec<Span>) -> Vec<Span> {
    raw.sort_by_key(|s| (s.start, s.rank));
    let mut out: Vec<Span> = Vec::new();
    for span in raw {
        match out.last_mut() {
            Some(open) if span.start < open.end => {
                open.end = open.end.max(span.end);
                open.rank = open.rank.min(span.rank);
            }
            _ => out.push(span),
        }
    }
    out
}

/// Whether `[start, end)` holds nothing but placeholders and the quotes or
/// punctuation around them: redacted already. `marks` is sorted.
fn only_marks(text: &str, marks: &[(usize, usize)], start: usize, end: usize) -> bool {
    let mut next = marks.partition_point(|&(_, mark_end)| mark_end <= start);
    let mut any = false;
    let mut at = start;
    while at < end {
        if let Some(&(_, mark_end)) = marks.get(next).filter(|&&(mark_start, _)| mark_start <= at) {
            any = true;
            at = mark_end;
            next += 1;
        } else if let Some(c) = text[at..].chars().next().filter(|c| NEUTRAL.contains(c)) {
            at += c.len_utf8();
        } else {
            return false;
        }
    }
    any
}

#[cfg(test)]
mod tests {
    use super::{next_char, prev_char};

    /// A rule pack is checked when it loads, but the scan loop must not rely
    /// on that: an offset past the end steps on, it does not index the text.
    #[test]
    fn stepping_past_the_end_of_the_text_does_not_panic() {
        assert_eq!(
            (next_char("", 0), next_char("a好", 1), next_char("a好", 4)),
            (1, 4, 5)
        );
        assert_eq!((next_char("a", 2), next_char("", 7)), (3, 8));
        assert_eq!(
            (prev_char("", 0), prev_char("a好", 4), prev_char("a好", 1)),
            (0, 1, 0)
        );
        assert_eq!((prev_char("a", 2), prev_char("", 1)), (2, 1));
    }
}
