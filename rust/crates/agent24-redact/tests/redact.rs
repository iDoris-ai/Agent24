//! The shared corpus is the desktop's test corpus
//! (`apps/desktop/src/main/knowledge-entry-redact.test.ts`), copied by hand
//! into `shared_corpus.json`. The bar is that nothing leaks, not that the
//! output is the desktop's byte for byte.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use agent24_redact::{Engine, MAX_REDACT_INPUT, RedactError, redact, scan};
use serde::Deserialize;

#[derive(Deserialize)]
struct Corpus {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    group: String,
    input: String,
    /// Substrings that must be gone from the redacted text.
    must_redact: Vec<String>,
    /// Plain text the desktop leaves alone, which must still be there.
    must_keep: Vec<String>,
}

fn corpus() -> Vec<Case> {
    let corpus: Corpus = serde_json::from_str(include_str!("shared_corpus.json")).unwrap();
    assert!(corpus.cases.len() > 150);
    corpus.cases
}

fn write_pack(dir: &std::path::Path, name: &str, pack: &serde_json::Value) {
    std::fs::write(dir.join(name), serde_json::to_string_pretty(pack).unwrap()).unwrap();
}

fn employee_pack() -> serde_json::Value {
    serde_json::json!({
        "pack_id": "acme-hr", "version": 3,
        "categories": { "employee_id": "工号" },
        "rules": [{ "id": "acme-employee-id", "category": "employee_id", "pattern": "EMP-[0-9]{6}", "not_after": "0-9" }],
        "cases": [{ "input": "ask EMP-004211 about it", "must_redact": ["EMP-004211"] }]
    })
}

#[test]
fn base_pack_redacts_everything_in_the_shared_corpus() {
    let engine = Engine::base().unwrap();
    let mut failures = Vec::new();
    for case in corpus() {
        let (out, hits) = redact(&case.input).unwrap();
        for secret in &case.must_redact {
            if out.contains(secret.as_str()) {
                failures.push(format!(
                    "[{}] LEAK {secret:?} in {out:?} from {:?}",
                    case.group, case.input
                ));
            }
        }
        for plain in &case.must_keep {
            if !out.contains(plain.as_str()) {
                failures.push(format!(
                    "[{}] LOST {plain:?} in {out:?} from {:?}",
                    case.group, case.input
                ));
            }
        }
        // The hits are sorted, apart, and account for the whole change.
        let mut rebuilt = String::new();
        let mut cursor = 0;
        for hit in &hits {
            assert!(hit.start >= cursor && hit.end > hit.start, "{hits:?}");
            rebuilt += &case.input[cursor..hit.start];
            rebuilt += &engine.placeholder(&hit.category).unwrap();
            cursor = hit.end;
        }
        assert_eq!(rebuilt + &case.input[cursor..], out);
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn redacted_text_scans_clean() {
    for case in corpus() {
        let (out, _) = redact(&case.input).unwrap();
        assert_eq!(scan(&out).unwrap(), vec![], "{:?} -> {out:?}", case.input);
    }
    // Random mixes of the tricky parts, as the desktop test builds them.
    let pieces = [
        "password=",
        "Token: ",
        "\"secret\": \"",
        "sk-",
        "abcdefghijklmnopqrstu",
        "〔已脱敏·凭据〕",
        "〔已脱敏·路径〕",
        "〔已脱敏·",
        " ",
        "\n",
        "\u{a0}",
        "@",
        "ex.com",
        "1380013",
        "8000",
        "+44 20 ",
        "4111 1111 ",
        "/Users/",
        "~/",
        "C:\\",
        "\\\\srv\\",
        "eyJ",
        "abcd.",
        ".",
        "\"",
        "'",
        ":",
        "=",
        "-----BEGIN RSA PRIVATE KEY-----",
        "-----END RSA PRIVATE KEY-----",
        "MIIB",
        "db.INTERNAL",
        "10.0.0.1",
        ":8080",
        "localhost:",
        "https://",
        "，",
        "。",
        "\\\"",
        "Bearer ",
        "eyJabcd.eyJ",
    ];
    let mut seed = 1669.0_f64;
    let mut random = || {
        seed = (seed * 1_103_515_245.0 + 12345.0) % 2_147_483_648.0;
        seed / 2_147_483_648.0
    };
    for _ in 0..3000 {
        let count = 1 + (random() * 14.0) as usize;
        let text: String = (0..count)
            .map(|_| pieces[(random() * pieces.len() as f64) as usize])
            .collect();
        let (out, _) = redact(&text).unwrap();
        assert_eq!(scan(&out).unwrap(), vec![], "{text:?} -> {out:?}");
    }
}

#[test]
fn placeholders_read_as_the_desktop_writes_them() {
    let engine = Engine::base().unwrap();
    let expected = [
        ("private_key", "〔已脱敏·私钥〕"),
        ("credential", "〔已脱敏·凭据〕"),
        ("email", "〔已脱敏·邮箱〕"),
        ("phone", "〔已脱敏·电话〕"),
        ("id_card", "〔已脱敏·证件号〕"),
        ("bank_card", "〔已脱敏·银行卡号〕"),
        ("path", "〔已脱敏·路径〕"),
        ("internal_address", "〔已脱敏·内网地址〕"),
    ];
    for (category, placeholder) in expected {
        assert_eq!(engine.placeholder(category).as_deref(), Some(placeholder));
    }
    assert_eq!(
        redact("write ada@example.com today").unwrap().0,
        "write 〔已脱敏·邮箱〕 today"
    );
    assert_eq!(engine.packs(), [("base".to_owned(), 1)]);
}

#[test]
fn an_external_pack_adds_a_rule() {
    let dir = tempfile::tempdir().unwrap();
    write_pack(dir.path(), "10-acme.json", &employee_pack());
    std::fs::write(dir.path().join("20-broken.json"), "{ not json").unwrap();
    std::fs::write(dir.path().join("notes.txt"), "not a pack").unwrap();

    let text = "ask EMP-004211 or ada@example.com";
    let mut engine = Engine::base().unwrap();
    assert_eq!(
        engine.redact(text).unwrap().0,
        "ask EMP-004211 or 〔已脱敏·邮箱〕"
    );

    let report = engine.load_packs(dir.path());
    assert_eq!(report.loaded, ["acme-hr"]);
    assert_eq!(report.rejected.len(), 1, "{:?}", report.rejected);
    assert!(report.rejected[0].0.ends_with("20-broken.json"));
    assert_eq!(
        engine.redact(text).unwrap().0,
        "ask 〔已脱敏·工号〕 or 〔已脱敏·邮箱〕"
    );
    assert_eq!(engine.packs().last(), Some(&("acme-hr".to_owned(), 3)));
    // Pulled out again: an engine without the pack does not have the rule.
    assert_eq!(redact(text).unwrap().0, "ask EMP-004211 or 〔已脱敏·邮箱〕");
}

#[test]
fn an_external_pack_cannot_shadow_a_base_rule() {
    let dir = tempfile::tempdir().unwrap();
    let mut shadow = employee_pack();
    shadow["rules"][0]["id"] = "email".into();
    shadow["rules"][0]["pattern"] = "never-matches-anything".into();
    shadow["cases"] = serde_json::json!([]);
    write_pack(dir.path(), "shadow.json", &shadow);
    let mut relabel = employee_pack();
    relabel["pack_id"] = "relabel".into();
    relabel["categories"]["email"] = "公开".into();
    write_pack(dir.path(), "relabel.json", &relabel);

    let mut engine = Engine::base().unwrap();
    let report = engine.load_packs(dir.path());
    assert!(report.loaded.is_empty());
    let errors: Vec<&RedactError> = report.rejected.iter().map(|(_, err)| err).collect();
    assert!(
        matches!(errors[0], RedactError::InvalidPack { pack, .. } if pack == "relabel"),
        "{errors:?}"
    );
    assert_eq!(
        errors[1],
        &RedactError::RuleConflict {
            pack: "acme-hr".into(),
            rule: "email".into()
        }
    );
    // The base pack works as before, and nothing of either pack stayed.
    assert_eq!(engine.packs().len(), 1);
    assert_eq!(
        engine
            .redact("ask EMP-004211 or ada@example.com")
            .unwrap()
            .0,
        "ask EMP-004211 or 〔已脱敏·邮箱〕"
    );
}

#[test]
fn a_pack_failing_its_own_cases_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mut pack = employee_pack();
    pack["cases"] = serde_json::json!([
        { "input": "ask EMP-004211 about it", "must_redact": ["EMP-004211"] },
        { "input": "badge B-77 at the door", "must_redact": ["B-77"] }
    ]);
    write_pack(dir.path(), "acme.json", &pack);

    let mut engine = Engine::base().unwrap();
    let report = engine.load_packs(dir.path());
    assert!(report.loaded.is_empty());
    assert_eq!(
        report.rejected[0].1,
        RedactError::CaseFailed {
            pack: "acme-hr".into(),
            case: 1
        }
    );
    assert_eq!(engine.redact("ask EMP-004211").unwrap().0, "ask EMP-004211");
}

#[test]
fn a_missing_pack_directory_is_reported_and_the_base_pack_still_works() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = Engine::base().unwrap();
    let report = engine.load_packs(&dir.path().join("absent"));
    assert!(report.loaded.is_empty());
    assert_eq!(report.rejected.len(), 1);
    assert_eq!(
        engine.redact("call 13800138000 now").unwrap().0,
        "call 〔已脱敏·电话〕 now"
    );
}

#[test]
fn overlong_input_is_refused() {
    let limit = "a".repeat(MAX_REDACT_INPUT);
    assert!(scan(&limit).unwrap().is_empty());
    assert_eq!(redact(&limit).unwrap().0, limit);
    let over = limit + "a";
    assert_eq!(
        redact(&over).unwrap_err(),
        RedactError::TooLong {
            len: MAX_REDACT_INPUT + 1
        }
    );
    assert_eq!(
        scan(&over).unwrap_err(),
        RedactError::TooLong {
            len: MAX_REDACT_INPUT + 1
        }
    );
    assert_eq!(
        Engine::base().unwrap().post_scan(&over).unwrap_err(),
        RedactError::TooLong {
            len: MAX_REDACT_INPUT + 1
        }
    );
    // Counted in UTF-16 units, as the desktop counts: three bytes here are one unit.
    assert!(scan(&"好".repeat(MAX_REDACT_INPUT)).is_ok());
}

/// A rule with `not_before` reads the character before a hit. That character
/// is judged in the text as it is: neither the start of the text nor a hit
/// just before may hide the next candidate.
#[test]
fn adjacent_candidates_at_the_start_are_both_redacted() {
    // Base rules, two candidates from the first character on.
    let cases: &[(&str, &[&str])] = &[
        ("13800138000 13900139000", &["13800138000", "13900139000"]),
        ("13800138000,13900139000", &["13800138000", "13900139000"]),
        ("a@b.co13800138000", &["a@b.co", "13800138000"]),
        (
            "+442071838750 +12025550199",
            &["442071838750", "12025550199"],
        ),
        (
            "11010519491231002X 110101199003078873",
            &["11010519491231002X", "110101199003078873"],
        ),
        (
            "11010519491231002X110101199003078873",
            &["110101199003078873"],
        ),
        (
            "110101199003078874 110101199003078873",
            &["110101199003078873"],
        ),
        (
            "4111111111111111 5500000000000004",
            &["4111111111111111", "5500000000000004"],
        ),
        ("4111111111111112 4111111111111111", &["4111111111111111"]),
        ("10.0.0.1 10.0.0.2", &["10.0.0.1", "10.0.0.2"]),
        ("10.0.0.1,192.168.1.1:80", &["10.0.0.1", "192.168.1.1"]),
        (
            "localhost:80,localhost:81",
            &["localhost:80", "localhost:81"],
        ),
        ("db.corp nas.local", &["db.corp", "nas.local"]),
        ("fe80::1 fd00::2", &["fe80::1", "fd00::2"]),
        ("C:\\a D:\\b", &["C:\\a", "D:\\b"]),
        ("file:/a file:/b", &["file:/a", "file:/b"]),
        ("~/a ~/b", &["~/a", "~/b"]),
    ];
    // One scan must find them all: `redact` scans again, which would hide a miss.
    let covered = |engine: &Engine, text: &str, secret: &str| {
        let at = text.find(secret).unwrap();
        let hits = engine.scan(text).unwrap();
        assert!(
            hits.iter()
                .any(|hit| hit.start <= at && hit.end >= at + secret.len()),
            "{secret:?} in {text:?}: {hits:?}"
        );
    };
    let base = Engine::base().unwrap();
    for (text, secrets) in cases {
        for secret in *secrets {
            covered(&base, text, secret);
        }
    }

    // Pack rules the base pack has no like of: a hit one character long, and
    // a first candidate that its validator turns down.
    let mut engine = Engine::base().unwrap();
    let pack = serde_json::json!({
        "pack_id": "edge", "version": 1,
        "categories": { "grade": "评级", "loose_id": "编号" },
        "rules": [
            { "id": "edge-grade", "category": "grade", "pattern": "[A-F]", "not_before": "0-9" },
            { "id": "edge-loose-id", "category": "loose_id", "pattern": "[0-9Xx]{18}", "not_before": "0-9", "validator": "cn_id" }
        ]
    });
    engine.add_pack(&pack.to_string()).unwrap();
    let starts = |text: &str| {
        engine
            .scan(text)
            .unwrap()
            .iter()
            .map(|hit| hit.start)
            .collect::<Vec<_>>()
    };
    assert_eq!(starts("AB"), [0, 1]);
    assert_eq!(starts("ABC 1D"), [0, 1, 2]);
    assert_eq!(starts("好AB"), [3, 4]);
    // `x` and seventeen digits fail the check; the number after the `x` passes it.
    covered(&engine, "x110101199003078873", "110101199003078873");
    covered(
        &engine,
        "x110101199003078873 x11010519491231002X",
        "11010519491231002X",
    );
}

/// The desktop's max-size inputs (`finishes max-size inputs within 2 seconds`
/// and `linear time on adversarial input`), with its time limits. Ignored by
/// default because an unoptimised build is many times slower; run it with
/// `cargo test --release -p agent24-redact -- --ignored`.
#[test]
#[ignore = "timing: run with --release"]
fn max_size_inputs_are_redacted_in_time() {
    let n = MAX_REDACT_INPUT;
    let fill = |unit: &str, tail: &str| unit.repeat((n - tail.len()) / unit.len()) + tail;
    let cases: Vec<(&str, String)> = vec![
        ("at signs", "a@".repeat(n / 2)),
        ("one digit run", "1".repeat(n)),
        ("one path", format!("/Users/{}", "x".repeat(n - 7))),
        ("eyJ run", "eyJ".repeat(n / 3)),
        ("many tokens", "token sk-abcdefghijklmnop ".repeat(n / 26)),
        ("tildes", "~/".repeat(n / 2)),
        (
            "BEGIN lines",
            "-----BEGIN RSA PRIVATE KEY-----\n".repeat(n / 32),
        ),
        ("keys with no value", "Token: ".repeat(n / 7)),
        ("many hosts", "a.corp ".repeat(n / 7)),
        ("+86 groups", "+86 ".repeat(n / 4)),
        (
            "one JWT through a long run (C9)",
            fill("sk-eyJa", ".eyJabcd.abcd"),
        ),
        (
            "BEGINs, then ENDs of another type (C10)",
            "-----BEGIN RSA PRIVATE KEY-----\n".repeat(8000)
                + &"-----END EC PRIVATE KEY-----\n".repeat(8000),
        ),
        ("many hits (C11)", fill("a@b.co ", "")),
        ("quoted values never closed", fill("pwd=\"", "")),
        ("quoted values on one line", fill("pwd=\"x ", "")),
        ("UNC near-misses", fill("\\\\a", "")),
        ("paths inside URLs", fill("http://x/Users/", "")),
        ("card groups", fill("123 ", "")),
        ("phone groups", fill("+1 ", "")),
        ("one value", format!("password={}", "x".repeat(n - 9))),
        ("JWT near-misses", fill("eyJaaaa.", "")),
        (
            "one-line key bodies",
            fill("-----BEGIN PRIVATE KEY----- AAAA ", ""),
        ),
        ("hosts", fill("a.lan.", "")),
        ("placeholders", fill("〔已脱敏·凭据〕", "")),
        ("keys inside one value", fill("pwd=", "")),
        (
            "keys inside one quoted value",
            format!("pwd=\"{}", &fill("pwd=\"x ", "\"")[5..]),
        ),
        ("escaped quotes", fill("pwd=\"\\\"", "")),
        (
            "Bearers inside a Bearer",
            format!("Bearer {}", &fill("bearerx", "")[7..]),
        ),
        (
            "one BEGIN, many ENDs",
            format!(
                "-----BEGIN PRIVATE KEY-----\n{}",
                &fill("-----END PRIVATE KEY-----\n", "")[28..]
            ),
        ),
        (
            "BEGINs of many types, no END",
            fill("-----BEGIN A B C PRIVATE KEY-----\nMIIB MIIB\n", ""),
        ),
        (
            "BEGINs inside one closed block",
            fill("-----BEGIN PRIVATE KEY-----\n", "-----END PRIVATE KEY-----"),
        ),
        (
            "BEGINs on one header line",
            format!(
                "-----BEGIN PRIVATE KEY-----\nX: {}",
                &fill("-----BEGIN PRIVATE KEY----- ", "")[31..]
            ),
        ),
        ("unclosed quotes (B2)", "pwd=\"".repeat(100_000)),
        (
            "URL-like input without an @ (C4)",
            "x://".repeat(60_000) + &"a:".repeat(60_000),
        ),
        (
            "glued hits, two passes",
            fill("x localhost:1localhost:1 ", ""),
        ),
    ];
    for (name, input) in cases {
        assert!(input.encode_utf16().count() <= n, "{name}");
        let started = std::time::Instant::now();
        scan(&input).unwrap();
        let scanned = started.elapsed();
        let started = std::time::Instant::now();
        let (out, _) = redact(&input).unwrap();
        let redacted = started.elapsed();
        println!("{name}: scan {scanned:.0?}, redact {redacted:.0?}");
        assert!(
            scanned.as_secs() < 2 && redacted.as_secs() < 4,
            "{name}: scan {scanned:?}, redact {redacted:?}"
        );
        // Clean, unless placeholders made it longer than the limit: then it is refused whole.
        match scan(&out) {
            Ok(hits) => assert_eq!(hits, vec![], "{name}"),
            Err(err) => assert!(matches!(err, RedactError::TooLong { .. }), "{name}"),
        }
    }
}

/// A pack's case must be redacted by the pack's own rules. Here the base pack
/// redacts the target and the pack's rule matches nothing.
#[test]
fn a_pack_whose_case_is_only_redacted_by_another_pack_is_rejected() {
    let mut engine = Engine::base().unwrap();
    let mut pack = employee_pack();
    pack["cases"] = serde_json::json!([{ "input": "write ada@example.com today", "must_redact": ["ada@example.com"] }]);
    let err = engine.add_pack(&pack.to_string()).unwrap_err();
    assert_eq!(
        err,
        RedactError::CaseFailed {
            pack: "acme-hr".into(),
            case: 0
        }
    );

    // A target that is not in the input proves nothing either.
    pack["cases"] =
        serde_json::json!([{ "input": "ask EMP-004211 about it", "must_redact": ["EMP-999999"] }]);
    assert_eq!(
        engine.add_pack(&pack.to_string()).unwrap_err(),
        RedactError::CaseFailed {
            pack: "acme-hr".into(),
            case: 0
        }
    );
    // One place is redacted by the pack, the other only by the base pack's `token=` rule.
    pack["cases"] = serde_json::json!([{ "input": "ask EMP-004211, token=EMP-0042119", "must_redact": ["EMP-004211"] }]);
    assert_eq!(
        engine.add_pack(&pack.to_string()).unwrap_err(),
        RedactError::CaseFailed {
            pack: "acme-hr".into(),
            case: 0
        }
    );

    assert_eq!(engine.packs().len(), 1);
    assert_eq!(
        engine.add_pack(&employee_pack().to_string()).unwrap(),
        "acme-hr"
    );
}

#[test]
fn a_pack_over_its_size_budgets_is_rejected() {
    let mut engine = Engine::base().unwrap();
    let reason =
        |engine: &mut Engine, pack: &serde_json::Value| match engine.add_pack(&pack.to_string()) {
            Err(RedactError::InvalidPack { reason, .. }) => reason,
            other => panic!("{other:?}"),
        };

    let mut many = employee_pack();
    many["rules"] = (0..129).map(|i| serde_json::json!({ "id": format!("acme-{i}"), "category": "employee_id", "pattern": format!("EMP{i}-[0-9]{{6}}") })).collect();
    assert!(reason(&mut engine, &many).contains("more than 128 rules"));

    // Fragments that multiply: eight rounds of ten copies each.
    let mut bomb = employee_pack();
    bomb["defs"] = serde_json::json!({ "a": "{{b}}{{b}}{{b}}{{b}}{{b}}{{b}}{{b}}{{b}}{{b}}{{b}}", "b": "x{{a}}" });
    bomb["rules"][0]["pattern"] = "EMP-{{a}}".into();
    assert!(reason(&mut engine, &bomb).contains("over 65536 bytes"));

    // Short to write, huge once compiled.
    let mut huge = employee_pack();
    huge["rules"][0]["pattern"] = r"EMP-(?:\pL{200}){200}".into();
    assert!(reason(&mut engine, &huge).contains("size limit"));

    assert_eq!(engine.packs().len(), 1);
    assert_eq!(
        engine.add_pack(&employee_pack().to_string()).unwrap(),
        "acme-hr"
    );
}

#[test]
fn post_scan_rules_cannot_claim_to_redact_or_create_placeholders() {
    let mut engine = Engine::base().unwrap();
    let mut pack = employee_pack();
    pack["rules"][0]["post_scan_only"] = true.into();
    assert!(matches!(
        engine.add_pack(&pack.to_string()),
        Err(RedactError::CaseFailed { .. })
    ));
    pack["cases"] = serde_json::json!([]);
    engine.add_pack(&pack.to_string()).unwrap();
    let text = "EMP-004211 password=〔已脱敏·工号〕";
    assert_eq!(
        engine.redact(text).unwrap().0,
        "EMP-004211 password=〔已脱敏·凭据〕"
    );
    let hits = engine.post_scan(text).unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].category, "employee_id");
    assert_eq!(hits[1].category, "credential");
}

/// Hits glued together show one per round: each needs the one before it gone.
/// `redact` goes on until a scan of its output is clean.
#[test]
fn glued_hits_are_redacted_until_the_text_scans_clean() {
    let mut cases: Vec<(String, &str)> = Vec::new();
    for count in 5..=8 {
        cases.push(("localhost:80".repeat(count), "localhost:80"));
        cases.push(("13800138000".repeat(count), ""));
        cases.push(("13800138000x".repeat(count), "13800138000"));
        cases.push(("+8613800138000".repeat(count), "13800138000"));
    }
    cases.push(("110101199003078873".repeat(5), ""));
    cases.push(("11010519491231002X".repeat(5), "11010519491231002X"));
    cases.push(("4111111111111111".repeat(5), ""));
    cases.push(("4111111111111111x".repeat(5), "4111111111111111"));
    for (text, secret) in cases {
        let (out, _) = redact(&text).unwrap();
        assert_eq!(scan(&out).unwrap(), vec![], "{text:?} -> {out:?}");
        // An empty secret marks one unbroken run of digits, which no rule reads as a number.
        assert!(
            secret.is_empty() || !out.contains(secret),
            "{text:?} -> {out:?}"
        );
    }
}

/// The exit filter fails closed: with hits still found when the rounds run
/// out, there is an error and no text.
#[test]
fn text_that_does_not_come_clean_is_an_error_not_a_result() {
    assert!(redact(&"localhost:80".repeat(32)).is_ok());
    assert_eq!(
        redact(&"localhost:80".repeat(40)).unwrap_err(),
        RedactError::NotConverged
    );
    // Scanning it still reports what is there.
    assert!(!scan(&"localhost:80".repeat(40)).unwrap().is_empty());
}

fn invalid_reason(engine: &mut Engine, pack: &serde_json::Value) -> String {
    match engine.add_pack(&pack.to_string()) {
        Err(RedactError::InvalidPack { reason, .. }) => reason,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_rule_whose_hit_can_be_empty_is_rejected_and_cannot_panic_a_scan() {
    let mut engine = Engine::base().unwrap();
    let mut pack = employee_pack();
    pack["cases"] = serde_json::json!([]);
    for pattern in [
        "(?P<hit>[0-9]*)",
        "[0-9]*",
        "x(?P<hit>[0-9]?)",
        "(?P<hit>a|)b",
        "EMP(?P<hit>)",
    ] {
        pack["rules"] = serde_json::json!([{ "id": "r", "category": "employee_id", "pattern": pattern, "not_before": "a", "validator": "luhn" }]);
        assert!(
            invalid_reason(&mut engine, &pack).contains("hit can be empty"),
            "{pattern}"
        );
    }
    assert_eq!(engine.packs().len(), 1);

    // A validator that turns down a hit at the very end of the text, with and
    // without `not_before`: the scan must step past the end, not index past it.
    pack["rules"] = serde_json::json!([
        { "id": "r1", "category": "employee_id", "pattern": "[0-9]+", "not_before": "a", "validator": "luhn" },
        { "id": "r2", "category": "employee_id", "pattern": "[0-9好]", "validator": "cn_id" },
        { "id": "r3", "category": "employee_id", "pattern": "好+", "not_before": "0-9", "validator": "luhn" }
    ]);
    engine.add_pack(&pack.to_string()).unwrap();
    for text in [
        "",
        "1",
        "abc 12",
        "好",
        "12好",
        "好好",
        "a1",
        "x 4111111111111111",
    ] {
        engine.scan(text).unwrap();
        engine.redact(text).unwrap();
    }
}

/// A label only counts as a placeholder once a rule uses it, and it is a few
/// Han characters, so a pack cannot make real text pass as redacted already.
#[test]
fn adding_a_pack_never_takes_a_hit_away() {
    let mut engine = Engine::base().unwrap();
    let disguised = "〔已脱敏·ada@example.com〕";
    assert_eq!(engine.scan(disguised).unwrap().len(), 1);
    let label_only = |label: &str| serde_json::json!({ "pack_id": format!("label-{label}"), "version": 1, "categories": { "c": label }, "rules": [] });
    for label in [
        "ada@example.com",
        "",
        "abc",
        "13800138000",
        "工 号",
        "工〕号",
        "〔工号",
        "一二三四五六七八九",
    ] {
        assert!(
            invalid_reason(&mut engine, &label_only(label)).contains("Han characters"),
            "{label:?}"
        );
    }
    assert_eq!(engine.scan(disguised).unwrap().len(), 1);

    // A category that no rule uses is not a placeholder.
    let unused = "password=〔已脱敏·邮件〕";
    assert_eq!(engine.scan(unused).unwrap().len(), 1);
    engine.add_pack(&label_only("邮件").to_string()).unwrap();
    assert_eq!(engine.scan(unused).unwrap().len(), 1);
    engine.add_pack(&employee_pack().to_string()).unwrap();
    assert_eq!(engine.packs().len(), 3);

    // Over the whole shared corpus: every hit of the base pack is still covered.
    let base = Engine::base().unwrap();
    let extra = [
        disguised.to_owned(),
        unused.to_owned(),
        "ask EMP-004211 or ada@example.com".to_owned(),
    ];
    for input in corpus().into_iter().map(|case| case.input).chain(extra) {
        let after = engine.scan(&input).unwrap();
        for hit in base.scan(&input).unwrap() {
            assert!(
                after
                    .iter()
                    .any(|a| a.start <= hit.start && a.end >= hit.end),
                "{input:?}: {hit:?} not in {after:?}"
            );
        }
    }
}

#[test]
fn a_pack_id_already_loaded_is_rejected() {
    let mut engine = Engine::base().unwrap();
    engine.add_pack(&employee_pack().to_string()).unwrap();
    // The same id again, with rules and categories that clash with nothing.
    let mut again = employee_pack();
    again["categories"] = serde_json::json!({ "badge": "门禁" });
    again["rules"] = serde_json::json!([{ "id": "acme-badge", "category": "badge", "pattern": "BADGE-[0-9]{4}" }]);
    again["cases"] = serde_json::json!([]);
    assert!(invalid_reason(&mut engine, &again).contains("pack_id"));
    again["pack_id"] = "base".into();
    assert!(invalid_reason(&mut engine, &again).contains("pack_id"));
    again["pack_id"] = "".into();
    assert!(invalid_reason(&mut engine, &again).contains("pack_id"));
    assert_eq!(engine.packs().len(), 2);
    assert_eq!(engine.redact("BADGE-1234").unwrap().0, "BADGE-1234");
}

#[test]
fn a_label_holding_a_placeholder_bracket_is_rejected() {
    let mut engine = Engine::base().unwrap();
    for label in ["工〕号", "〔工号", "工号〕"] {
        let mut pack = employee_pack();
        pack["categories"]["employee_id"] = label.into();
        assert!(
            invalid_reason(&mut engine, &pack).contains("label"),
            "{label}"
        );
    }
    assert_eq!(engine.packs().len(), 1);
}

#[test]
fn a_pattern_fragment_that_is_not_defined_is_rejected() {
    let mut engine = Engine::base().unwrap();
    let mut pack = employee_pack();
    pack["rules"][0]["pattern"] = "EMP-{{digits}}".into();
    assert!(invalid_reason(&mut engine, &pack).contains("{{name}} in its pattern is not defined"));
    // Defined, it loads; the base pack's fragments can be used too.
    pack["defs"] = serde_json::json!({ "digits": "[0-9]{6}[{{sp}}]?" });
    engine.add_pack(&pack.to_string()).unwrap();
}
