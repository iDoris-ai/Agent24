#![allow(clippy::unwrap_used)]

use agent24_redact::Engine;
use serde::Deserialize;

type Spans = Vec<(String, usize, usize)>;

#[derive(Deserialize)]
struct Fixture {
    cases: Vec<Case>,
    known_differences: Vec<Difference>,
}

#[derive(Deserialize)]
struct Case {
    input: String,
    text: String,
    post_scan: Spans,
}

#[derive(Deserialize)]
struct Difference {
    #[serde(flatten)]
    desktop: Case,
    reason: String,
    rust_text: String,
    rust_post_scan: Option<Spans>,
}

#[test]
fn rust_and_ts_redaction_agree_on_the_shared_corpus() {
    let fixture: Fixture = serde_json::from_str(include_str!("fixtures/redaction.json")).unwrap();
    assert!(!fixture.cases.is_empty());
    assert!(!fixture.known_differences.is_empty());
    let engine = Engine::base().unwrap();
    let mut failures = Vec::new();
    let mut check = |input: &str, text: &str, expected: &Spans| {
        let actual = engine.redact(input).unwrap().0;
        let hits: Spans = engine
            .post_scan(input)
            .unwrap()
            .into_iter()
            .map(|hit| (hit.category, hit.start, hit.end))
            .collect();
        if actual != text || hits != *expected {
            failures.push(format!(
                "{input:?}: {actual:?} {hits:?}, expected {text:?} {expected:?}"
            ));
        }
    };
    for case in fixture.cases {
        check(&case.input, &case.text, &case.post_scan);
    }
    for diff in fixture.known_differences {
        let case = diff.desktop;
        assert!(!diff.reason.is_empty());
        assert_ne!(case.text, diff.rust_text, "{}", case.input);
        check(
            &case.input,
            &diff.rust_text,
            diff.rust_post_scan.as_ref().unwrap_or(&case.post_scan),
        );
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
