//! The named checks a rule may ask for. Each gets the text and the span the
//! rule's pattern matched, and returns where the hit ends, or `None` for no hit.

use std::collections::BTreeMap;
use std::ops::Range;

pub(crate) type Validator = fn(&str, Range<usize>, &mut Memo) -> Option<usize>;

/// One scan's answers to "where is the next END line of this type", so a text
/// of many BEGIN lines is not searched to its end once for each of them.
#[derive(Default)]
pub(crate) struct Memo(BTreeMap<String, (usize, Option<usize>)>);

pub(crate) fn by_name(name: &str) -> Option<Validator> {
    match name {
        "luhn" => Some(luhn),
        "cn_id" => Some(cn_id),
        "pem_closed" => Some(pem_closed),
        "pem_open" => Some(pem_open),
        _ => None,
    }
}

/// 13–19 digits passing Luhn. The span may hold several groups of digits; the
/// longest run of whole groups that passes wins, so the hit may end early.
fn luhn(text: &str, hit: Range<usize>, _: &mut Memo) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut digits = Vec::new();
    let mut cuts = Vec::new();
    for at in hit {
        let Some(byte) = bytes.get(at).filter(|b| b.is_ascii_digit()) else {
            continue;
        };
        digits.push(u32::from(byte - b'0'));
        if !bytes.get(at + 1).is_some_and(u8::is_ascii_digit) {
            cuts.push((digits.len(), at + 1));
        }
    }
    let passes = |count: usize| {
        let sum: u32 = digits
            .iter()
            .take(count)
            .rev()
            .enumerate()
            .map(|(i, &d)| {
                if i % 2 == 0 {
                    d
                } else if d > 4 {
                    d * 2 - 9
                } else {
                    d * 2
                }
            })
            .sum();
        sum.is_multiple_of(10)
    };
    cuts.into_iter()
        .rev()
        .find(|&(count, _)| (13..=19).contains(&count) && passes(count))
        .map(|(_, end)| end)
}

/// GB 11643: seventeen digits and a check character.
fn cn_id(text: &str, hit: Range<usize>, _: &mut Memo) -> Option<usize> {
    const WEIGHTS: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    const CODES: &[u8; 11] = b"10X98765432";
    let (check, body) = text.as_bytes().get(hit.clone())?.split_last()?;
    if body.len() != WEIGHTS.len() || !body.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let sum: u32 = body
        .iter()
        .zip(WEIGHTS)
        .map(|(d, w)| u32::from(d - b'0') * w)
        .sum();
    (CODES.get((sum % 11) as usize) == Some(&check.to_ascii_uppercase())).then_some(hit.end)
}

/// The end of the first `-----END <type>PRIVATE KEY-----` after the
/// `-----BEGIN <type>PRIVATE KEY-----` that opens the span, for the same type.
fn pem_close(text: &str, hit: &Range<usize>, memo: &mut Memo) -> Option<usize> {
    const TAIL: &str = "PRIVATE KEY-----";
    let head = text.get(hit.clone())?;
    let begin = head.get(..head.find(TAIL)? + TAIL.len())?;
    let end_line = format!("-----END{}", begin.strip_prefix("-----BEGIN")?);
    let body = hit.start + begin.len();
    // (searched from, found at): good for any later start that is not past the find.
    let (from, found) = memo.0.entry(end_line.clone()).or_insert((usize::MAX, None));
    if *from > body || found.is_some_and(|at| at < body) {
        (*from, *found) = (body, text.get(body..)?.find(&end_line).map(|at| body + at));
    }
    found.map(|at| at + end_line.len())
}

/// A key block runs through the END line of its own type, whatever lies between.
fn pem_closed(text: &str, hit: Range<usize>, memo: &mut Memo) -> Option<usize> {
    pem_close(text, &hit, memo)
}

/// Holds only for a block with no END line of its type: the span stands as matched.
fn pem_open(text: &str, hit: Range<usize>, memo: &mut Memo) -> Option<usize> {
    pem_close(text, &hit, memo).is_none().then_some(hit.end)
}
