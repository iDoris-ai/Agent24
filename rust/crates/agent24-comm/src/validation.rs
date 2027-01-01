use serde_json::Value;
use zeroize::Zeroizing;

use crate::{CommError, is_valid_npub};

pub(crate) fn invalid_if_blank(field: &'static str, value: &str) -> Result<(), CommError> {
    if value.trim().is_empty() {
        Err(CommError::Invalid(format!("{field} must not be empty")))
    } else {
        Ok(())
    }
}

/// Unicode general category Cf (format controls), which includes the bidi
/// overrides and isolates (U+202A-202E, U+2066-2069) that can make a name read
/// differently from what it is. U+200C/U+200D (joiners) are allowed: scripts
/// such as Persian and Indic need them for ordinary words.
pub(crate) fn is_format_control(c: char) -> bool {
    matches!(c as u32,
        0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x0890..=0x0891 | 0x08E2
        | 0x180E | 0x200B | 0x200E..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064
        | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD
        | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A
        | 0xE0001 | 0xE0020..=0xE007F)
}

/// The nickname contract for NEW names (create, contact add, restore) and for
/// export: at most 128 characters and 512 UTF-8 bytes, the same as the desktop.
/// Existing longer names still list and work for everything except export
/// (`default` deliberately does not check it); export and restore of such a
/// name answer `nickname_too_long`.
pub(crate) const NICKNAME_MAX_CHARS: usize = 128;
pub(crate) const NICKNAME_MAX_BYTES: usize = 512;

pub(crate) fn check_nickname_len(value: &str) -> Result<(), CommError> {
    if value.chars().count() > NICKNAME_MAX_CHARS || value.len() > NICKNAME_MAX_BYTES {
        return Err(CommError::Coded(
            axum::http::StatusCode::BAD_REQUEST,
            "nickname_too_long",
            format!(
                "a nickname may have at most {NICKNAME_MAX_CHARS} characters ({NICKNAME_MAX_BYTES} bytes)"
            ),
        ));
    }
    Ok(())
}

pub(crate) fn invalid_if_bad_name(field: &'static str, value: &str) -> Result<(), CommError> {
    invalid_if_blank(field, value)?;
    if value
        .chars()
        .any(|c| c.is_control() || is_format_control(c))
    {
        return Err(CommError::Invalid(format!(
            "{field} must not contain control or invisible formatting characters"
        )));
    }
    Ok(())
}

pub(crate) struct UnlockSecret(pub(crate) Zeroizing<String>);

impl<'de> serde::Deserialize<'de> for UnlockSecret {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        String::deserialize(deserializer).map(|value| Self(Zeroizing::new(value)))
    }
}

pub(crate) fn validate_contact_target(name: &str) -> Result<(), CommError> {
    invalid_if_bad_name("name", name)?;
    if name.starts_with("npub1") && !is_valid_npub(name) {
        return Err(CommError::Invalid(
            "name is not a well-formed npub".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) const MAX_RELAYS: usize = 8;

/// Longest relay URL accepted (the desktop shows every URL in full in its
/// confirmation, so the limit is shared with `comm-validate.ts`).
const MAX_RELAY_URL_BYTES: usize = 256;

/// An accepted relay URL: printable ASCII only (no
/// homoglyph, bidi or zero-width trick can hide in it), `wss://`, or `ws://`
/// only for loopback; a host, no userinfo, no query, no fragment.
pub(crate) fn check_relay_url(url: &str) -> Result<(), CommError> {
    let bad = |why: &str| CommError::Invalid(format!("relay url rejected: {why}"));
    if url.is_empty() || url.len() > MAX_RELAY_URL_BYTES {
        return Err(bad("length must be 1..=256 bytes"));
    }
    if !url.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(bad("only printable ASCII is allowed"));
    }
    let (secure, rest) = if let Some(rest) = url.strip_prefix("wss://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("ws://") {
        (false, rest)
    } else {
        return Err(bad("not a ws:// or wss:// url"));
    };
    if rest.contains(['?', '#']) {
        return Err(bad("a query string or fragment is not allowed"));
    }
    // `@` in the PATH is fine; in the authority it would be userinfo.
    let authority = rest.split('/').next().unwrap_or("");
    if authority.contains('@') {
        return Err(bad("credentials in the url are not allowed"));
    }
    // host[:port] or [v6][:port]: a valid host and an optional numeric port,
    // nothing after the closing bracket but a port.
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (inside, after) = v6
            .split_once(']')
            .ok_or_else(|| bad("unterminated [ in the host"))?;
        if inside.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(bad("invalid IPv6 address"));
        }
        let port = match after {
            "" => None,
            _ => Some(
                after
                    .strip_prefix(':')
                    .ok_or_else(|| bad("unexpected text after the host"))?,
            ),
        };
        (inside, port)
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    if host.is_empty() {
        return Err(bad("the url has no host"));
    }
    if !authority.starts_with('[')
        && (host.starts_with(['.', '-'])
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'))
    {
        return Err(bad("invalid host name"));
    }
    if let Some(port) = port
        && (port.is_empty()
            || port.len() > 5
            || !port.bytes().all(|b| b.is_ascii_digit())
            || port.parse::<u32>().is_ok_and(|n| n == 0 || n > 65535))
    {
        return Err(bad("the port must be a number from 1 to 65535"));
    }
    if !secure && !is_loopback_host(host) {
        return Err(bad("ws:// is only allowed for loopback hosts; use wss://"));
    }
    Ok(())
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    if host == "localhost" || host == "::1" {
        return true;
    }
    match host.parse::<std::net::Ipv4Addr>() {
        Ok(ip) => ip.octets()[0] == 127,
        Err(_) => false,
    }
}

pub(crate) fn classify_send_result(data: Value) -> Result<Value, CommError> {
    let published_to = data
        .get("published_to")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let history_stored_false = data.get("history_stored").and_then(Value::as_bool) == Some(false);
    let queue_state_unknown =
        data.get("queue_state_unknown").and_then(Value::as_bool) == Some(true);
    // A publish can succeed even when local bookkeeping failed.
    let audit_error = data
        .get("audit_error")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if published_to > 0 && (history_stored_false || queue_state_unknown || audit_error) {
        return Err(CommError::Partial(data));
    }
    let layer = if published_to > 0 { "L2" } else { "L1" };
    let mut data = data;
    if let Value::Object(map) = &mut data {
        map.insert("layer".to_owned(), Value::String(layer.to_owned()));
    }
    Ok(data)
}

pub(crate) fn conversation_peer_ok(name: &str) -> bool {
    (!name.is_empty()
        && !name.starts_with('-')
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
        || (name.len() == 63
            && name.starts_with("npub1")
            && name[5..].bytes().all(|b| {
                b == b'0'
                    || (b'2'..=b'9').contains(&b)
                    || (b'a'..=b'c').contains(&b)
                    || (b'h'..=b'j').contains(&b)
                    || b == b'n'
                    || (b'p'..=b'z').contains(&b)
            }))
}

pub(crate) fn with_event_id(mut data: Value, event_id: &str) -> Value {
    if let Value::Object(map) = &mut data {
        map.insert("event_id".to_owned(), Value::String(event_id.to_owned()));
    }
    data
}

pub(crate) const MAX_BODY_BYTES: usize = 32 * 1024;
pub(crate) const MAX_INVITEES: usize = 100;

/// 32 lowercase hex chars: group ids, logical (message) ids, invite ids.
pub(crate) fn hex32(field: &'static str, value: &str) -> Result<(), CommError> {
    if value.len() == 32
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err(CommError::Invalid(format!(
            "{field} must be 32 lowercase hex characters"
        )))
    }
}

pub(crate) fn text(field: &'static str, value: &str, max: usize) -> Result<(), CommError> {
    if value.trim().is_empty() {
        Err(CommError::Invalid(format!("{field} must not be empty")))
    } else if value.len() > max || value.contains('\0') {
        Err(CommError::Invalid(format!(
            "{field} is too long or contains a NUL byte"
        )))
    } else {
        Ok(())
    }
}

pub(crate) fn npub(field: &'static str, value: &str) -> Result<(), CommError> {
    if is_valid_npub(value) {
        Ok(())
    } else {
        Err(CommError::Invalid(format!("{field} is not a valid npub")))
    }
}

impl UnlockSecret {
    pub(crate) fn validate(&self) -> Result<(), CommError> {
        if !(1..=4096).contains(&self.0.len()) {
            return Err(CommError::Invalid("password must be 1..=4096 bytes".into()));
        }
        Ok(())
    }
}
