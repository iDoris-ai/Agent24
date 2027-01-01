#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use serde_json::{Value, json};

fn base() -> Value {
    serde_json::from_str(TEST_LOCK).unwrap()
}

fn parse(value: &Value) -> Result<ComponentLock, LockError> {
    ComponentLock::parse(&value.to_string())
}

fn set(pointer: &str, to: Value) -> Value {
    let mut value = base();
    *value.pointer_mut(pointer).unwrap() = to;
    value
}

#[test]
fn valid_lock_parses_and_resolves_urls() {
    let lock = parse(&base()).unwrap();
    let asset = lock.asset_for("darwin-arm64").unwrap();
    assert_eq!(
        lock.asset_url(asset),
        "https://github.com/example/demo/releases/download/v1.2.3/demo-v1.2.3-darwin-arm64.tar.gz"
    );
    assert!(lock.asset_for("linux-x64").is_none());
    assert!(lock.accepts_contract("1.1.0") && lock.accepts_contract("1.9.0"));
    assert!(!lock.accepts_contract("1.0.9") && !lock.accepts_contract("2.1.0"));
    assert!(!lock.accepts_contract("junk"));
}

#[test]
fn rejects_unknown_fields_everywhere() {
    for pointer in [
        "",
        "/source",
        "/contract",
        "/assets/darwin-arm64",
        "/signing",
        "/requires",
        "/provides/0",
    ] {
        let mut value = base();
        value
            .pointer_mut(pointer)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("surprise".into(), json!(1));
        assert!(
            matches!(parse(&value), Err(LockError::Json(_))),
            "unknown field accepted at {pointer:?}"
        );
    }
}

#[test]
fn rejects_wrong_schema_versions() {
    assert!(matches!(
        parse(&set("/schema", json!(1))),
        Err(LockError::Schema(1))
    ));
    assert!(matches!(
        parse(&set("/schema", json!(3))),
        Err(LockError::Schema(3))
    ));
}

#[test]
fn rejects_invalid_values() {
    let cases = [
        ("/id", json!("Demo")),
        ("/id", json!("")),
        ("/version", json!("1.2.3")),
        ("/version", json!("v1.2.3-rc1")),
        ("/source/commit", json!("abc")),
        ("/source/repo", json!("https://example.com/x")),
        ("/contract/tested", json!("2.0.0")),
        ("/contract/tested", json!("1.0.0")),
        ("/assets/darwin-arm64/sha256", json!("A".repeat(64))),
        ("/assets/darwin-arm64/sha256", json!("ab")),
        ("/assets/darwin-arm64/name", json!("../x.tar.gz")),
        ("/assets/darwin-arm64/files", json!([])),
        ("/assets/darwin-arm64/files", json!(["demo", "../x"])),
        ("/assets/darwin-arm64/files", json!(["demo", "demo"])),
        ("/assets/darwin-arm64/executables", json!([])),
        ("/assets/darwin-arm64/executables", json!(["other"])),
        ("/assets/darwin-arm64/executables", json!(["demo", "demo"])),
        ("/signing/macos_team_id", json!("hyap444fn9")),
        ("/signing/macos_team_id", json!("SHORT")),
        (
            "/release_url_base",
            json!("http://github.com/example/demo/releases/download"),
        ),
        (
            "/release_url_base",
            json!("https://github.com:444/example/demo/releases/download"),
        ),
        (
            "/release_url_base",
            json!("https://github.com/other/demo/releases/download"),
        ),
        (
            "/release_url_base",
            json!("https://evil.invalid/example/demo/releases/download"),
        ),
        ("/assets/darwin-arm64/files", json!(["demo", "a\nb"])),
        ("/assets/darwin-arm64/files", json!(["demo", "a\u{7f}b"])),
        ("/provides/0/id", json!("X")),
        ("/provides/0/id", json!("a")),
    ];
    for (pointer, to) in cases {
        assert!(
            matches!(parse(&set(pointer, to.clone())), Err(LockError::Invalid(_))),
            "{pointer} = {to} accepted"
        );
    }
}

#[test]
fn macos_assets_require_signing_and_linux_do_not() {
    let mut value = base();
    value.as_object_mut().unwrap().remove("signing");
    assert!(matches!(parse(&value), Err(LockError::Invalid("signing"))));
    let asset = value["assets"]["darwin-arm64"].take();
    value["assets"] = json!({ "linux-x64": asset });
    parse(&value).unwrap();
}

#[test]
fn executables_field_is_required() {
    let mut value = base();
    value["assets"]["darwin-arm64"]
        .as_object_mut()
        .unwrap()
        .remove("executables");
    assert!(matches!(parse(&value), Err(LockError::Json(_))));
}

#[test]
fn duplicate_capability_ids_are_rejected() {
    let mut value = base();
    let first = value["provides"][0].clone();
    value["provides"].as_array_mut().unwrap().push(first);
    assert!(matches!(
        parse(&value),
        Err(LockError::Invalid("provides.id"))
    ));
}

#[test]
fn reproducible_digests_are_validated_and_kept_separate() {
    let mut value = base();
    value["reproducible"] = json!({
        "toolchain": "go1.26.4", "recipe": "go build",
        "unsigned_sha256": { "darwin-arm64": "c".repeat(64) }
    });
    let lock = parse(&value).unwrap();
    let unsigned = &lock.reproducible.as_ref().unwrap().unsigned_sha256["darwin-arm64"];
    assert_ne!(unsigned, &lock.assets["darwin-arm64"].sha256);
    value["reproducible"]["unsigned_sha256"] = json!({ "darwin-arm64": "zz" });
    assert!(parse(&value).is_err());
    value["reproducible"]["unsigned_sha256"] = json!({ "linux-x64": "c".repeat(64) });
    assert!(parse(&value).is_err());
}

#[test]
fn platform_keys() {
    assert_eq!(platform_key("macos", "aarch64").unwrap(), "darwin-arm64");
    assert_eq!(platform_key("linux", "x86_64").unwrap(), "linux-x64");
    assert!(platform_key("windows", "x86_64").is_none());
    assert_eq!(
        platform_key_from_triple("aarch64-apple-darwin").unwrap(),
        "darwin-arm64"
    );
    assert_eq!(
        platform_key_from_triple("x86_64-unknown-linux-gnu").unwrap(),
        "linux-x64"
    );
    assert!(platform_key_from_triple("garbage").is_none());
}

#[test]
fn cli_major_minor_contract_versions_and_id_only_provides_parse() {
    // Hyphae's published lock: `tested` is `major.minor`, provides carry ids only.
    let mut value = set(
        "/contract",
        json!({ "name": "hyphae-cli", "major": 1, "min_minor": 0, "tested": "1.0" }),
    );
    value["provides"] = json!([{ "id": "nostr-dm" }, { "id": "nostr-relay" }]);
    let lock = parse(&value).unwrap();
    assert!(
        lock.provides
            .iter()
            .all(|p| p.name.is_none() && p.summary.is_none())
    );
    assert!(lock.accepts_contract("1.0") && lock.accepts_contract("1.3"));
    assert!(lock.accepts_contract("1.3.0"));
    for bad in [
        "2.0", "0.9", "1", "1.0.0.0", "1.x", "01.0", "1.0-rc1", "+1.0", "1.0 ",
    ] {
        assert!(!lock.accepts_contract(bad), "{bad}");
    }
    let value = set("/contract/tested", json!("2.0"));
    assert!(matches!(
        parse(&value),
        Err(LockError::Invalid("contract.tested"))
    ));
}

#[test]
fn health_failures_before_degraded_is_optional_and_typed() {
    assert_eq!(
        parse(&base()).unwrap().health_failures_before_degraded,
        None
    );
    let mut value = base();
    value["health_failures_before_degraded"] = json!(5);
    assert_eq!(
        parse(&value).unwrap().health_failures_before_degraded,
        Some(5)
    );
    value["health_failures_before_degraded"] = json!("five");
    assert!(parse(&value).is_err());
    value["health_failures_before_degraded"] = json!(-1);
    assert!(parse(&value).is_err());
}

#[test]
fn run_section_is_optional_and_checked() {
    assert!(parse(&base()).unwrap().run.is_none());
    let mut value = base();
    value["run"] =
        json!({ "form": "resident", "args": ["--port", "{port}"], "ready_http_path": "/" });
    let run = parse(&value).unwrap().run.unwrap();
    assert_eq!(run.form, RunForm::Resident);
    assert_eq!(run.args, ["--port", "{port}"]);
    value["run"]["ready_http_path"] = json!("health");
    assert!(matches!(
        parse(&value),
        Err(LockError::Invalid("run.ready_http_path"))
    ));
    value["run"] = json!({ "form": "sidecar", "ready_http_path": "/" });
    assert!(matches!(parse(&value), Err(LockError::Json(_))));
}

// ---- J-20 ready breakdown, J-21 stop grace cap ----

#[test]
fn ready_flag_and_reasons_are_optional_and_checked() {
    let mut value = base();
    value["run"] = json!({ "form": "resident", "ready_http_path": "/health" });
    let run = parse(&value).unwrap().run.unwrap();
    assert_eq!((run.ready_flag, run.ready_reasons.len()), (None, 0));
    value["run"]["ready_flag"] = json!("ready");
    value["run"]["ready_reasons"] = json!(["daily_unbound_reason", "phase"]);
    let run = parse(&value).unwrap().run.unwrap();
    assert_eq!(run.ready_flag.as_deref(), Some("ready"));
    assert_eq!(run.ready_reasons, ["daily_unbound_reason", "phase"]);
    for flag in [json!(""), json!("a b"), json!("a.b"), json!("x".repeat(65))] {
        let mut bad = value.clone();
        bad["run"]["ready_flag"] = flag;
        invalid(&bad, "run.ready_flag");
    }
    for reasons in [
        json!(["a", "b", "c", "d", "e"]),
        json!([""]),
        json!(["a/b"]),
    ] {
        let mut bad = value.clone();
        bad["run"]["ready_reasons"] = reasons;
        invalid(&bad, "run.ready_reasons");
    }
    // Reasons without a flag mean nothing.
    let mut bad = value.clone();
    bad["run"].as_object_mut().unwrap().remove("ready_flag");
    invalid(&bad, "run.ready_reasons");
    value["run"]["ready_flag"] = json!(true);
    assert!(matches!(parse(&value), Err(LockError::Json(_))));
}

#[test]
fn stop_grace_is_at_most_thirty_seconds() {
    let mut value = base();
    value["stop_grace_ms"] = json!(STOP_GRACE_MAX_MS);
    assert_eq!(parse(&value).unwrap().stop_grace_ms, Some(30_000));
    value["stop_grace_ms"] = json!(STOP_GRACE_MAX_MS + 1);
    invalid(&value, "stop_grace_ms");
}

// ---- J-19 `run.env` ----

fn with_env(env: Value) -> Value {
    let mut value = base();
    value["run"] = json!({ "form": "resident", "ready_http_path": "/", "env": env });
    value
}

fn env_error(env: Value) -> String {
    match parse(&with_env(env)) {
        Err(error @ LockError::RunEnv(_)) => error.to_string(),
        other => panic!("expected a run.env refusal, got {other:?}"),
    }
}

#[test]
fn run_env_is_optional_and_takes_names_and_template_values() {
    let mut value = base();
    value["run"] = json!({ "form": "resident", "ready_http_path": "/" });
    assert!(parse(&value).unwrap().run.unwrap().env.is_empty());
    let run = parse(&with_env(json!({
        "A24_URL": "http://127.0.0.1:{port}/", "_X": "{data_dir}/a", "PLAIN9": ""
    })))
    .unwrap()
    .run
    .unwrap();
    assert_eq!(run.env["A24_URL"], "http://127.0.0.1:{port}/");
    assert_eq!(run.env.len(), 3);
    // Exactly at the limits.
    let full: serde_json::Map<String, Value> = (0..RUN_ENV_MAX_ENTRIES)
        .map(|i| (format!("K{i:02}"), json!("")))
        .collect();
    assert!(parse(&with_env(Value::Object(full))).is_ok());
    assert!(parse(&with_env(json!({ "K": "v".repeat(RUN_ENV_MAX_BYTES - 1) }))).is_ok());
    // Not a string map: the JSON shape is refused.
    assert!(matches!(
        parse(&with_env(json!({ "K": 1 }))),
        Err(LockError::Json(_))
    ));
    assert!(matches!(
        parse(&with_env(json!(["K"]))),
        Err(LockError::Json(_))
    ));
}

#[test]
fn run_env_refuses_reserved_names_of_every_kind() {
    for name in [
        "PATH",
        "HOME",
        "TMPDIR",
        "LANG",
        "NODE_OPTIONS",
        "path",
        "Home",
        "DYLD_INSERT_LIBRARIES",
        "DYLD_LIBRARY_PATH",
        "dyld_x",
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
    ] {
        let message = env_error(json!({ name: "x" }));
        assert!(message.contains("is reserved"), "{name}: {message}");
        assert!(message.contains(name), "{name}: {message}");
        println!("{name}: {message}");
    }
    // Close but not reserved.
    assert!(
        parse(&with_env(
            json!({ "PATHS": "x", "LDX": "x", "MY_LANG": "x" })
        ))
        .is_ok()
    );
}

#[test]
fn run_env_refuses_bad_names_values_and_sizes() {
    for name in ["", "1ABC", "A-B", "A B", "A=B", "Ä", "A.B"] {
        let message = env_error(json!({ name: "x" }));
        assert!(
            message.contains("is not an environment variable name"),
            "{name:?}: {message}"
        );
        println!("{name:?}: {message}");
    }
    for value in ["{content_files}", "a{secret}b", "{PORT}"] {
        let message = env_error(json!({ "K": value }));
        assert!(message.contains("template variable"), "{value}: {message}");
        println!("{value}: {message}");
    }
    let message = env_error(json!({ "K": "a\u{0}b" }));
    assert!(message.contains("NUL"), "{message}");
    let many: serde_json::Map<String, Value> = (0..=RUN_ENV_MAX_ENTRIES)
        .map(|i| (format!("K{i:02}"), json!("")))
        .collect();
    let message = env_error(Value::Object(many));
    assert!(message.contains("entries, at most 32"), "{message}");
    println!("{message}");
    let message = env_error(json!({ "K": "v".repeat(RUN_ENV_MAX_BYTES) }));
    assert!(
        message.contains("bytes of names and values, at most 8192"),
        "{message}"
    );
    println!("{message}");
}

// ---- CS-2 (COMPONENT-SPEC-v1 甲.3 / 甲.5 / 甲.9) ----

const ARK_LOCK: &str = include_str!("../../../../../locks/ark.lock.json");

/// A lock whose asset is a direct download: no `contract`, no `release_url_base`.
fn direct() -> Value {
    let mut value = base();
    let object = value.as_object_mut().unwrap();
    object.remove("contract");
    object.remove("release_url_base");
    value["signing"] = json!({ "unsigned": "third-party program" });
    value["assets"]["darwin-arm64"]["url"] = json!("https://downloads.example/demo.tar.gz");
    value["assets"]["darwin-arm64"]["bytes"] = json!(1234);
    value["run"] = json!({
        "form": "resident",
        "args": ["--port={port}", "--data", "{data_dir}", "{content_files}"],
        "ready_http_path": "/"
    });
    value["content"] = json!([{
        "id": "pack-1", "file": "pack.zim", "url": "https://downloads.example/pack.zim",
        "bytes": 10, "sha256": "ab46e0180090ef5143b8fb6ea98b0333f2ef9c3a137bab2dc3cf7307960476d5",
        "default": true,
        "name": { "zh": "包", "en": "Pack", "th": "แพ็ก" },
        "summary": { "zh": "说明", "en": "Summary", "th": "สรุป" }
    }]);
    value
}

fn direct_with(pointer: &str, to: Value) -> Value {
    let mut value = direct();
    *value.pointer_mut(pointer).unwrap() = to;
    value
}

fn invalid(value: &Value, field: &str) {
    match parse(value) {
        Err(LockError::Invalid(f)) => assert_eq!(f, field),
        other => panic!("expected Invalid({field}), got {other:?}"),
    }
}

#[test]
fn new_fields_parse_and_have_the_documented_defaults() {
    // Existing locks carry none of the new fields: defaults apply.
    let old = parse(&base()).unwrap();
    assert_eq!(old.start, Start::OnDemand);
    assert_eq!(old.content_dir(), "content");
    assert!(old.content.is_empty() && old.ui.is_none());
    let asset = old.asset_for("darwin-arm64").unwrap();
    assert!(asset.url.is_none() && asset.bytes.is_none());

    let mut value = direct();
    value["start"] = json!("background");
    value["content_dir"] = json!("library");
    value["ui"] = json!({ "path": "/" });
    let lock = parse(&value).unwrap();
    assert_eq!(lock.start, Start::Background);
    assert_eq!(lock.content_dir(), "library");
    assert_eq!(lock.ui.as_ref().unwrap().path, "/");
    assert_eq!(lock.content[0].name.zh, "包");
    assert!(lock.content[0].lang.is_none());
    assert!(lock.contract.is_none() && !lock.accepts_contract("1.2.0"));
    let asset = lock.asset_for("darwin-arm64").unwrap();
    assert_eq!(
        lock.asset_url(asset),
        "https://downloads.example/demo.tar.gz"
    );
    assert_eq!(asset.bytes, Some(1234));

    for dir in ["a/b", "..", "a\\b", ""] {
        let mut bad_dir = direct();
        bad_dir["content_dir"] = json!(dir);
        invalid(&bad_dir, "content_dir");
    }
    let mut bad_ui = direct();
    bad_ui["ui"] = json!({ "path": "no-slash" });
    invalid(&bad_ui, "ui.path");
    let mut bad_start = direct();
    bad_start["start"] = json!("immediately");
    assert!(matches!(parse(&bad_start), Err(LockError::Json(_))));
}

#[test]
fn contract_and_release_base_may_be_omitted_only_with_an_asset_url() {
    // Control: with `url` on every asset both may be absent.
    parse(&direct()).unwrap();
    // A release asset (no `url`) needs both, as before.
    for (field, reported) in [
        ("contract", "contract"),
        ("release_url_base", "release_url_base"),
    ] {
        let mut value = base();
        value.as_object_mut().unwrap().remove(field);
        invalid(&value, reported);
    }
    // Neither of them and no `url`.
    let mut value = direct();
    value["assets"]["darwin-arm64"]
        .as_object_mut()
        .unwrap()
        .remove("url");
    invalid(&value, "release_url_base");
    // One asset with `url` does not excuse another without.
    let mut mixed = direct();
    let mut second = mixed["assets"]["darwin-arm64"].clone();
    second.as_object_mut().unwrap().remove("url");
    mixed["assets"]["darwin-x64"] = second;
    invalid(&mixed, "release_url_base");
}

#[test]
fn asset_url_must_be_https_without_credentials_and_carry_bytes() {
    parse(&direct()).unwrap();
    for url in [
        "http://downloads.example/demo.tar.gz",
        "https://user:secret@downloads.example/demo.tar.gz",
        "https://downloads.example/demo.tar.gz#frag",
        "ftp://downloads.example/demo.tar.gz",
        "/relative",
    ] {
        invalid(
            &direct_with("/assets/darwin-arm64/url", json!(url)),
            "assets.url",
        );
    }
    let mut no_bytes = direct();
    no_bytes["assets"]["darwin-arm64"]
        .as_object_mut()
        .unwrap()
        .remove("bytes");
    invalid(&no_bytes, "assets.bytes");
    invalid(
        &direct_with("/assets/darwin-arm64/bytes", json!(0)),
        "assets.bytes",
    );
}

#[test]
fn unsigned_and_team_id_cannot_be_mixed() {
    // Controls: each form alone is valid.
    parse(&direct()).unwrap();
    parse(&base()).unwrap();
    for signing in [
        json!({ "unsigned": "why", "macos_team_id": "HYAP444FN9", "notarized": true }),
        json!({ "unsigned": "why", "macos_team_id": "HYAP444FN9" }),
        json!({ "unsigned": "why", "notarized": true }),
        json!({ "unsigned": "" }),
        json!({ "unsigned": "   " }),
    ] {
        invalid(&direct_with("/signing", signing), "signing.unsigned");
    }
    // Neither form.
    invalid(&direct_with("/signing", json!({})), "signing.macos_team_id");
    // Unsigned needs `bytes` on every asset even for a GitHub release asset.
    let mut value = base();
    value["signing"] = json!({ "unsigned": "why" });
    invalid(&value, "assets.bytes");
}

#[test]
fn run_args_outside_the_template_allow_list_are_rejected() {
    // Control: the three known variables, `{port}` inside a longer string.
    parse(&direct()).unwrap();
    for arg in [
        "{home}",
        "--dir={state_dir}",
        "{}",
        "{port}{PORT}",
        "{ port }",
    ] {
        invalid(
            &direct_with("/run/args", json!(["--port={port}", arg])),
            "run.args",
        );
    }
    // Not a template: a brace that never closes, plain text.
    parse(&direct_with("/run/args", json!(["--json", "{", "plain"]))).unwrap();
}

#[test]
fn content_files_must_be_a_whole_argument() {
    parse(&direct_with("/run/args", json!(["{content_files}"]))).unwrap();
    for arg in [
        "--zim={content_files}",
        "{content_files} ",
        "{content_files}{port}",
    ] {
        invalid(&direct_with("/run/args", json!([arg])), "run.args");
    }
}

#[test]
fn content_entries_are_checked_when_the_lock_is_parsed() {
    parse(&direct()).unwrap();
    for id in ["Pack", "pack_1", "pack 1", "pack/1", "", "-pack", "pack;rm"] {
        invalid(&direct_with("/content/0/id", json!(id)), "content.id");
    }
    for file in ["a/b.zim", "a\\b.zim", "..", "../b.zim", "", "/abs.zim"] {
        invalid(&direct_with("/content/0/file", json!(file)), "content.file");
    }
    invalid(
        &direct_with("/content/0/url", json!("http://downloads.example/pack.zim")),
        "content.url",
    );
    invalid(&direct_with("/content/0/bytes", json!(0)), "content.bytes");
    invalid(
        &direct_with("/content/0/sha256", json!("abc")),
        "content.sha256",
    );
    // `bytes` is mandatory, `name` is a full `Localized`, `title` is not a field.
    for (remove, add) in [("bytes", None), ("name", None), ("name", Some("title"))] {
        let mut value = direct();
        let item = value["content"][0].as_object_mut().unwrap();
        let taken = item.remove(remove).unwrap();
        if let Some(add) = add {
            item.insert(add.into(), taken);
        }
        assert!(matches!(parse(&value), Err(LockError::Json(_))), "{remove}");
    }
    let mut partial = direct();
    partial["content"][0]["name"] = json!({ "zh": "包", "en": "Pack" });
    assert!(matches!(parse(&partial), Err(LockError::Json(_))));
    // `lang` is optional (control: present).
    let mut with_lang = direct();
    with_lang["content"][0]["lang"] = json!("zh");
    assert_eq!(
        parse(&with_lang).unwrap().content[0].lang.as_deref(),
        Some("zh")
    );
    // Duplicate id or file.
    let mut twice = direct();
    let copy = twice["content"][0].clone();
    twice["content"].as_array_mut().unwrap().push(copy);
    invalid(&twice, "content.id");
}

#[test]
fn verified_lock_reads_like_the_lock_it_wraps() {
    let verified = VerifiedLock::embedded(TEST_LOCK).unwrap();
    assert_eq!(verified.id, "demo");
    // An embedded constant that is not a valid lock is still refused.
    assert!(matches!(
        VerifiedLock::embedded("{\"schema\":1}"),
        Err(LockError::Schema(1))
    ));
}

/// The Ark lock (乙.3) is a valid embedded lock. What the generic lifecycle makes of
/// it is pinned in `resident/lock_tests.rs`.
#[test]
fn ark_lock_in_locks_dir_parses_with_the_real_kiwix_file_lists() {
    let lock = VerifiedLock::embedded(ARK_LOCK).unwrap();
    assert_eq!((lock.id.as_str(), lock.version.as_str()), ("ark", "v4.0.0"));
    assert!(lock.contract.is_none() && lock.release_url_base.is_none());
    assert!(lock.signing.as_ref().unwrap().unsigned.is_some());
    assert_eq!(lock.content_dir(), "library");
    assert_eq!(lock.start, Start::OnDemand);
    assert_eq!(lock.ui.as_ref().unwrap().path, "/");
    assert_eq!(lock.content.len(), 8);
    assert!(
        lock.run
            .as_ref()
            .unwrap()
            .args
            .contains(&RUN_ARG_CONTENT_FILES.to_owned())
    );
    for (platform, arch, bytes) in [
        ("darwin-arm64", "arm64", 9_962_585),
        ("darwin-x64", "x86_64", 10_650_561),
    ] {
        let asset = lock.asset_for(platform).unwrap();
        let dir = format!("kiwix-tools_macos-{arch}-4.0.0");
        assert_eq!(asset.bytes, Some(bytes));
        assert_eq!(
            asset.files,
            ["kiwix-manage", "kiwix-search", "kiwix-serve"].map(|f| format!("{dir}/{f}"))
        );
        assert_eq!(asset.executables, [format!("{dir}/kiwix-serve")]);
        assert_eq!(
            lock.asset_url(asset),
            format!("https://download.kiwix.org/release/kiwix-tools/{dir}.tar.gz")
        );
    }
}

#[test]
fn moved_first_party_locks_still_parse() {
    let hyphae =
        VerifiedLock::embedded(include_str!("../../../../../locks/hyphae.lock.json")).unwrap();
    assert_eq!(hyphae.id, "hyphae");
    assert_eq!(hyphae.start, Start::Background);
    assert!(hyphae.accepts_contract("2.1"));
    assert!(!hyphae.accepts_contract("2.0"));
    assert!(hyphae.run.as_ref().unwrap().secret.is_some());
    let contract = hyphae.contract.as_ref().unwrap();
    assert_eq!(contract.name, hyphae.id);
    assert_eq!((contract.major, contract.min_minor), (2, 1));
    for capability in ["nostr-dm", "message-in"] {
        assert!(hyphae.provides.iter().any(|p| p.id == capability));
    }
    let idoris =
        VerifiedLock::embedded(include_str!("../../../../../locks/idoris.lock.json")).unwrap();
    assert_eq!(idoris.id, "idoris");
    assert!(idoris.contract.is_some() && idoris.release_url_base.is_some());
    assert_eq!(idoris.start, Start::Background);
    assert_eq!(idoris.stop_grace_ms, Some(20_000));
    let run = idoris.run.as_ref().unwrap();
    assert!(run.secret.is_some(), "launch secret on stdin");
}

/// Field shape of the resident-service lock drafted by
/// `apps/desktop/scripts/pack-open-design-resident.mjs` (file list cut to the
/// executables and the entry): a direct GitHub asset, our Team ID, node as
/// `executables[0]` and a `-e` argument without template braces.
///
/// Set `A24_RESIDENT_LOCK_DRAFT=<path>` to run the same checks on a full draft
/// written by the packer's `lock` stage (release session).
#[test]
fn packaged_resident_lock_draft_shape_parses() {
    if let Some(path) = std::env::var_os("A24_RESIDENT_LOCK_DRAFT") {
        let full = std::fs::read_to_string(path).unwrap();
        check_resident_draft(&full);
    }
    check_resident_draft(RESIDENT_DRAFT);
}

fn check_resident_draft(text: &str) {
    let lock = ComponentLock::parse(text).unwrap();
    let asset = lock.asset_for("darwin-arm64").unwrap();
    assert_eq!(asset.executables[0], "open-design-0.26.1/bin/node");
    assert_eq!(lock.asset_url(asset), asset.url.clone().unwrap());
    let signing = lock.signing.as_ref().unwrap();
    assert_eq!(
        (signing.macos_team_id.as_str(), signing.notarized),
        ("HYAP444FN9", true)
    );
    let run = lock.run.as_ref().unwrap();
    assert_eq!(run.ready_http_path, "/api/ready");
    assert_eq!(run.args[3..], ["--port={port}", "--data-dir={data_dir}"]);
    assert_eq!(lock.stop_grace_ms, Some(15_000));
    assert_eq!(lock.start, Start::OnDemand);
    assert_eq!(lock.ui.as_ref().unwrap().path, "/");
    // A brace in the -e code would be read as an unknown template variable.
    let mut value: Value = serde_json::from_str(text).unwrap();
    value["run"]["args"][1] = json!("if (x) { y() }");
    invalid(&value, "run.args");
}

const RESIDENT_DRAFT: &str = r#"
{
  "schema": 2,
  "id": "open-design",
  "version": "v0.26.1",
  "source": {
    "repo": "https://github.com/iDoris-ai/open-design-agent24",
    "commit": "7e2b0014724f1f81119f6d6cffb5a57671c17d05"
  },
  "signing": {
    "macos_team_id": "HYAP444FN9",
    "notarized": true
  },
  "assets": {
    "darwin-arm64": {
      "name": "open-design-0.26.1-darwin-arm64.tar.gz",
      "url": "https://github.com/iDoris-ai/open-design-agent24/releases/download/agent24-resident-v0.26.1-1/open-design-0.26.1-darwin-arm64.tar.gz",
      "bytes": 293141952,
      "sha256": "dff40b9b3c83dc6ed4b247804f0e64441ba231765d4d6e8143bd86e041856165",
      "files": [
        "open-design-0.26.1/app/node_modules/@esbuild/darwin-arm64/bin/esbuild",
        "open-design-0.26.1/app/node_modules/@ffmpeg-installer/darwin-arm64/ffmpeg",
        "open-design-0.26.1/app/node_modules/node-pty/prebuilds/darwin-arm64/spawn-helper",
        "open-design-0.26.1/app/prebundled/agent24-resident.cjs",
        "open-design-0.26.1/bin/node",
        "open-design-0.26.1/open-design/bin/libexec/opencode/opencode",
        "open-design-0.26.1/open-design/bin/vela"
      ],
      "executables": [
        "open-design-0.26.1/bin/node",
        "open-design-0.26.1/app/node_modules/@esbuild/darwin-arm64/bin/esbuild",
        "open-design-0.26.1/app/node_modules/@ffmpeg-installer/darwin-arm64/ffmpeg",
        "open-design-0.26.1/app/node_modules/node-pty/prebuilds/darwin-arm64/spawn-helper",
        "open-design-0.26.1/open-design/bin/libexec/opencode/opencode",
        "open-design-0.26.1/open-design/bin/vela"
      ]
    }
  },
  "run": {
    "form": "resident",
    "args": [
      "-e",
      "process.argv.splice(1,0,require('path').join(process.execPath,'..','..','app','prebundled','agent24-resident.cjs'));require(process.argv[1])",
      "--",
      "--port={port}",
      "--data-dir={data_dir}"
    ],
    "ready_http_path": "/api/ready"
  },
  "stop_grace_ms": 15000,
  "ui": {
    "path": "/"
  },
  "start": "on_demand",
  "provides": [],
  "requires": {
    "kernel": [],
    "operations": []
  }
}
"#;
