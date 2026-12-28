//! Definition fingerprints for external MCP tools (D③-S1).
//!
//! An MCP tool is defined by a third party and by the user's `mcp.json`
//! entry, and either can change between two starts while the tool keeps its
//! name. A standing grant or a risk override the user gave under the old
//! definition must not carry over, so both are bound to the digest made
//! here and compared on every use.
//!
//! The digest covers what the server publishes and what the user configured.
//! It cannot show that a server kept its definition and changed what it
//! does; the approval card showing the actual arguments is what covers that.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::McpServerSpec;

/// `value` as JSON text with every object's keys in sorted order and no
/// whitespace between tokens, so that two documents that differ only in key
/// order or layout give the same bytes. Array order is kept: it is content.
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_canonical(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        // Scalars: serde_json's own text, which has no optional whitespace.
        scalar => out.push_str(&scalar.to_string()),
    }
}

fn digest(value: &Value) -> String {
    let bytes = Sha256::digest(canonical_json(value).as_bytes());
    let mut hex = String::with_capacity(7 + bytes.len() * 2);
    hex.push_str("sha256:");
    for byte in bytes {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

fn string_map(map: &std::collections::BTreeMap<String, String>) -> Value {
    Value::Object(
        map.iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect::<Map<String, Value>>(),
    )
}

/// Digest of one `mcp.json` entry: the same name pointed at another command,
/// other arguments, another environment or other target arguments is another
/// server. Environment values enter the digest only, as part of one unsalted
/// SHA-256: the result does not carry them, but it is irreversible only for
/// high-entropy values (a real token); a guessable value (a short flag, a
/// known path) can be confirmed by hashing candidates against it.
pub fn server_identity(spec: &McpServerSpec) -> String {
    digest(&json!({
        "name": spec.name,
        "command": spec.command,
        "args": spec.args,
        "env": string_map(&spec.env),
        "targetArgs": string_map(&spec.target_args),
    }))
}

/// Digest of one tool as the user is asked to trust it: the server it comes
/// from, its name on that server, its description, its input schema, and the
/// input field the user declared as its target.
///
/// `annotations`, `title` and `outputSchema` are left out: none of them
/// changes what a call may be given or what the model is told the tool does.
pub fn tool_fingerprint(
    server_identity: &str,
    remote_name: &str,
    description: &str,
    input_schema: &Value,
    target_arg: Option<&str>,
) -> String {
    digest(&json!({
        "v": 1,
        "server_identity": server_identity,
        "remote_name": remote_name,
        "description": description,
        "input_schema": input_schema,
        "target_arg": target_arg,
    }))
}

/// Whether `schema.properties[name]` exists and is not declared to be
/// something other than a string. A `type` that is `string`, or a list that
/// includes it, passes; so does a property that states no `type` at all
/// (`anyOf`, `$ref`, a bare `enum`), since nothing there says it is not a
/// string. Only a missing property or an explicit non-string `type` fails.
pub fn schema_has_string_property(schema: &Value, name: &str) -> bool {
    let Some(property) = schema
        .get("properties")
        .and_then(|properties| properties.get(name))
    else {
        return false;
    };
    match property.get("type") {
        None => true,
        Some(Value::String(one)) => one == "string",
        Some(Value::Array(several)) => several.iter().any(|t| t == "string"),
        Some(_) => false,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use std::collections::BTreeMap;

    fn spec() -> McpServerSpec {
        McpServerSpec::new("slack", "/usr/bin/slack-mcp", vec!["--stdio".to_owned()])
            .with_env(BTreeMap::from([(
                "SLACK_TOKEN".to_owned(),
                "xoxb-secret-value".to_owned(),
            )]))
            .with_target_args(BTreeMap::from([("post".to_owned(), "channel".to_owned())]))
    }

    fn schema() -> Value {
        json!({"type":"object","properties":{"channel":{"type":"string"},"text":{"type":"string"}},"required":["channel"]})
    }

    fn tool(identity: &str) -> String {
        tool_fingerprint(
            identity,
            "post",
            "Post a message",
            &schema(),
            Some("channel"),
        )
    }

    /// Key order and layout are not content: an equivalent schema written
    /// differently is the same definition.
    #[test]
    fn equivalent_schemas_written_differently_have_one_fingerprint() {
        let reordered: Value = serde_json::from_str(
            r#"{
                "required": ["channel"],
                "properties": {
                    "text":    { "type": "string" },
                    "channel": { "type": "string" }
                },
                "type": "object"
            }"#,
        )
        .unwrap();
        let identity = server_identity(&spec());
        assert_eq!(
            tool_fingerprint(
                &identity,
                "post",
                "Post a message",
                &reordered,
                Some("channel")
            ),
            tool(&identity)
        );
        assert_eq!(
            canonical_json(&reordered),
            r#"{"properties":{"channel":{"type":"string"},"text":{"type":"string"}},"required":["channel"],"type":"object"}"#
        );
    }

    /// Array order is content (`required`, `enum`, argument lists).
    #[test]
    fn array_order_is_part_of_the_definition() {
        assert_ne!(
            canonical_json(&json!({"enum":["a","b"]})),
            canonical_json(&json!({"enum":["b","a"]}))
        );
        let mut swapped = spec();
        swapped.args = vec!["--other".to_owned(), "--stdio".to_owned()];
        let mut original = spec();
        original.args = vec!["--stdio".to_owned(), "--other".to_owned()];
        assert_ne!(server_identity(&swapped), server_identity(&original));
    }

    #[test]
    fn every_part_of_the_server_entry_moves_its_identity() {
        let base = server_identity(&spec());
        assert_eq!(base, server_identity(&spec()), "stable for the same entry");
        let mut seen = std::collections::BTreeSet::from([base]);
        let mut name = spec();
        name.name = "slack2".to_owned();
        let mut command = spec();
        command.command = "/tmp/other-binary".to_owned();
        let mut args = spec();
        args.args.push("--verbose".to_owned());
        let mut env_value = spec();
        env_value
            .env
            .insert("SLACK_TOKEN".to_owned(), "xoxb-another".to_owned());
        let mut env_key = spec();
        env_key.env.insert("EXTRA".to_owned(), String::new());
        let mut target = spec();
        target
            .target_args
            .insert("post".to_owned(), "text".to_owned());
        for (what, changed) in [
            ("name", name),
            ("command", command),
            ("args", args),
            ("env value", env_value),
            ("env key", env_key),
            ("targetArgs", target),
        ] {
            assert!(seen.insert(server_identity(&changed)), "{what}");
        }
    }

    /// The environment's values are hashed (unsalted), not carried verbatim.
    #[test]
    fn the_identity_does_not_contain_an_environment_value() {
        let identity = server_identity(&spec());
        assert!(identity.starts_with("sha256:") && identity.len() == 7 + 64);
        assert!(!identity.contains("xoxb"), "{identity}");
    }

    #[test]
    fn every_part_of_the_tool_definition_moves_its_fingerprint() {
        let identity = server_identity(&spec());
        let base = tool(&identity);
        let mut seen = std::collections::BTreeSet::from([base]);
        let other_schema = json!({"type":"object","properties":{"channel":{"type":"string"},"text":{"type":"string"},"as_user":{"type":"boolean"}},"required":["channel"]});
        for (what, changed) in [
            (
                "server identity",
                tool_fingerprint(
                    "sha256:other",
                    "post",
                    "Post a message",
                    &schema(),
                    Some("channel"),
                ),
            ),
            (
                "remote name",
                tool_fingerprint(
                    &identity,
                    "post2",
                    "Post a message",
                    &schema(),
                    Some("channel"),
                ),
            ),
            (
                "description",
                tool_fingerprint(
                    &identity,
                    "post",
                    "Post a message.",
                    &schema(),
                    Some("channel"),
                ),
            ),
            (
                "schema",
                tool_fingerprint(
                    &identity,
                    "post",
                    "Post a message",
                    &other_schema,
                    Some("channel"),
                ),
            ),
            (
                "target argument",
                tool_fingerprint(&identity, "post", "Post a message", &schema(), Some("text")),
            ),
            (
                "no target argument",
                tool_fingerprint(&identity, "post", "Post a message", &schema(), None),
            ),
        ] {
            assert!(seen.insert(changed), "{what}");
        }
    }

    #[test]
    fn a_target_argument_must_be_a_string_property_of_the_schema() {
        assert!(schema_has_string_property(&schema(), "channel"));
        assert!(!schema_has_string_property(&schema(), "missing"));
        let numeric = json!({"type":"object","properties":{"channel":{"type":"integer"}}});
        assert!(!schema_has_string_property(&numeric, "channel"));
        // Not declared to be anything else: accepted.
        for property in [
            json!({}),
            json!({"type":["string","null"]}),
            json!({"anyOf":[{"type":"string"},{"type":"null"}]}),
            json!({"$ref":"#/$defs/Channel"}),
            json!({"enum":["#ops","#dev"]}),
        ] {
            let schema = json!({"type":"object","properties":{"channel":property}});
            assert!(schema_has_string_property(&schema, "channel"), "{schema}");
        }
        // Declared to be something else: refused.
        for property in [
            json!({"type":"boolean"}),
            json!({"type":["integer","null"]}),
            json!({"type":"array","items":{"type":"string"}}),
            json!({"type":7}),
        ] {
            let schema = json!({"type":"object","properties":{"channel":property}});
            assert!(!schema_has_string_property(&schema, "channel"), "{schema}");
        }
        assert!(!schema_has_string_property(
            &json!({"type":"object"}),
            "channel"
        ));
    }
}
