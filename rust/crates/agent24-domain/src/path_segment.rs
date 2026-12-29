//! How the kernel reads a proxied module path (ME4-1.3.2 design §7.2).
//!
//! One reading, used twice: the constrained proxy
//! (`agent24_os_proto::proxy`) decides from it whether a path may be forwarded
//! at all, and the declared-operation match ([`crate::operation`]) decides
//! from it which operation, and so which assurance level, a request is. If
//! the two read a path differently, a client can spell one route so that the
//! kernel picks a weaker level than the route the module will serve.
//!
//! Moved here from the proxy unchanged so both sides share it.

/// Decoding rounds after the first (strict) one — enough for `%25`-nested
/// encodings a module might peel one layer per framework hop.
pub const EXTRA_DECODE_ROUNDS: usize = 3;

/// The canonical segments of `rest` (a path relative to the namespace,
/// empty or starting with `/`), as the proxy judges them. `None` when the
/// proxy refuses the path: a segment that does not decode cleanly, or any dot
/// segment in any form a server may fold to one. Empty segments (`//`, a
/// trailing `/`, a segment that is only `;params`) are dropped, as a server
/// that collapses them would.
///
/// Design v3 (H-B): ANY dot segment is refused, not resolved. The kernel
/// forwards the RAW path, so resolving `..` only in ITS OWN view let
/// `/_a24/scheduler/fired/../../..` (first canonical segment: none) or
/// `/_a24/..` through to a module that prefix-matches `/_a24/…`. A dot
/// segment is judged in every form a server may fold to one: after decoding,
/// after cutting at `;`/`?`/`#` (servlet path parameters: `..;`, `..;a=b`,
/// `..%3B`; a decoded `..%3F`, `..%23frag`), and after dropping trailing
/// spaces/dots (IIS: `..%20`, `...`) — i.e. a non-empty base made only of `.`
/// and ` ` (design v3.1, L1/L2; also covers an all-space segment, which an
/// IIS-style server collapses to empty).
#[must_use]
pub fn canonical_segments(rest: &str) -> Option<Vec<String>> {
    let mut stack: Vec<String> = Vec::new();
    for raw in rest.split('/') {
        let seg = canonical_segment(raw)?;
        let base = seg.split([';', '?', '#']).next().unwrap_or("");
        if !base.is_empty() && base.chars().all(|c| c == '.' || c == ' ') {
            return None;
        }
        if base.is_empty() {
            continue;
        }
        stack.push(seg);
    }
    Some(stack)
}

/// What a lenient server routes a canonical segment as: cut at the first `;`
/// (path parameters), `?` or `#` (a decoded delimiter a sloppy module might
/// re-parse), with trailing `.` / space dropped (IIS-style servers strip
/// them — design v2, H2). Compare keys ASCII case-insensitively.
#[must_use]
pub fn segment_key(segment: &str) -> &str {
    segment
        .split([';', '?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches(['.', ' '])
}

/// Round 1 strict (any `%` not followed by two hex digits → reject), later
/// rounds lenient (decode valid `%XX`, leave the rest), until a fixed point.
/// Every intermediate form must be valid UTF-8 and free of `/`, `\`, NUL and
/// other control characters — an encoded slash at ANY depth is refused.
#[must_use]
pub fn canonical_segment(raw: &str) -> Option<String> {
    if raw.bytes().any(|b| b == b'\\') {
        return None;
    }
    let mut cur = decode_percent(raw, true)?;
    reject_structural(&cur)?;
    for _ in 0..EXTRA_DECODE_ROUNDS {
        let next = decode_percent(&cur, false)?;
        if next == cur {
            return Some(cur);
        }
        reject_structural(&next)?;
        cur = next;
    }
    // Still changing after the last round: pathological nesting.
    (decode_percent(&cur, false)? == cur).then_some(cur)
}

fn reject_structural(s: &str) -> Option<()> {
    let bad = s.chars().any(|c| c == '/' || c == '\\' || c.is_control());
    (!bad).then_some(())
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// `strict`: any `%` not followed by two hex digits is a rejection (round 1).
/// Otherwise (later rounds): decode valid `%XX`, leave everything else —
/// including a lone `%` — untouched, so the fixed-point loop above can tell
/// "nothing left to decode" from "this round changed something".
#[must_use]
pub fn decode_percent(s: &str, strict: bool) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let pair = bytes
                .get(i + 1)
                .and_then(|&h| hex_digit(h))
                .zip(bytes.get(i + 2).and_then(|&l| hex_digit(l)));
            match pair {
                Some((h, l)) => {
                    out.push(h * 16 + l);
                    i += 3;
                    continue;
                }
                None if strict => return None,
                None => {}
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}
