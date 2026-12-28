#![allow(clippy::unwrap_used)]

use super::*;
use crate::capabilities::{bridge, first_party::test_peer, unix_now};
use crate::enroll_api::{BridgeRole, EnrollAuthority};
use agent24_components::resident::{ContentCatalog, ContentItem};
use agent24_components::{
    ComponentLock, ComponentState, ResidentOptions, ResidentRegistry, VerifiedLock,
    lock::Localized, sign::Unsigned,
};
use axum::body::{Body, to_bytes};
use axum::http::Request;
use std::{fs, path::Path as FsPath, sync::Arc, time::Duration};
use tower::ServiceExt;

fn text(value: &str) -> Localized {
    Localized {
        zh: format!("{value}-zh"),
        en: value.into(),
        th: format!("{value}-th"),
    }
}

/// A registry with two components that belong to no real module: `demo`
/// declares content (in `files/`), `plain` declares none.
fn fixture_registry(root: &FsPath) -> ResidentRegistry {
    let lock = |id: &str| {
        let mut value: serde_json::Value =
            serde_json::from_str(agent24_components::lock::TEST_LOCK).unwrap();
        value["id"] = id.into();
        value["run"] = serde_json::json!({ "form": "resident", "ready_http_path": "/" });
        VerifiedLock::for_test(ComponentLock::parse(&value.to_string()).unwrap())
    };
    let mut registry = ResidentRegistry::new(
        vec![lock("demo"), lock("plain")],
        &ResidentOptions {
            root: root.into(),
            child_program: "/usr/bin/false".into(),
            child_args: vec![],
            platform: "darwin-arm64".into(),
            verifier: Arc::new(Unsigned),
            ready_timeout: Duration::from_secs(1),
        },
    );
    registry
        .declare_content(
            "demo",
            ContentCatalog {
                dir: "files".into(),
                items: vec![ContentItem {
                    id: "item-1".into(),
                    file: "item-1.bin".into(),
                    lang: None,
                    default: true,
                    name: text("one"),
                    summary: text("sum"),
                    bytes: 4096,
                    // Never fetched: the tests below only download what is installed.
                    url: "https://example.invalid/item-1.bin".into(),
                    sha256: "0".repeat(64),
                }],
            },
        )
        .unwrap();
    registry
}

async fn json(res: Response) -> serde_json::Value {
    serde_json::from_slice(&to_bytes(res.into_body(), 65536).await.unwrap()).unwrap()
}

#[tokio::test]
async fn generic_content_routes_serve_a_fixture_component_by_role() {
    let dir = tempfile::tempdir().unwrap();
    let (mut state, host, creative) = crate::server::tests::capability_state().await;
    state.resident_components = Arc::new(fixture_registry(dir.path()));
    let issue = |role| {
        let mut peer = test_peer("daemon-test");
        peer.bridge = role;
        state.first_party.as_ref().unwrap().issue(&peer).unwrap()
    };
    let shell = issue(None);
    let acp = issue(Some(BridgeRole::Acp));
    let mcp = issue(Some(BridgeRole::Mcp));
    let store = state.capabilities.as_ref().unwrap();
    let auth = store
        .authenticate_bearer(&shell.secret, unix_now())
        .unwrap();
    let (module, _, _) =
        bridge::issue_wechat_bridge(store, &auth, unix_now(), |_| async { Ok(()) })
            .await
            .unwrap()
            .into_bearer_parts();
    let registry = state.resident_components.clone();
    let app = crate::server::build_router(state);
    let call = |token: &str, method: &str, path: &str| {
        app.clone().oneshot(
            Request::builder()
                .method(method)
                .uri(format!("/api/v1/components/{path}"))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
    };

    let list = call(&shell.secret, "GET", "demo/content").await.unwrap();
    assert_eq!(list.status(), StatusCode::OK);
    let body = to_bytes(list.into_body(), 65536).await.unwrap();
    assert_eq!(
        std::str::from_utf8(&body).unwrap(),
        r#"{"items":[{"id":"item-1","file":"item-1.bin","default":true,"name":{"zh":"one-zh","en":"one","th":"one-th"},"summary":{"zh":"sum-zh","en":"sum","th":"sum-th"},"bytes":4096,"installed":false}],"needs_restart":false}"#
    );

    let file = dir.path().join("demo/files/item-1.bin");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::File::create(&file).unwrap().set_len(4096).unwrap();
    let listed = json(call(&shell.secret, "GET", "demo/content").await.unwrap()).await;
    assert_eq!(listed["items"][0]["installed"], true);

    // Bridges and module tokens: every write is refused before the handler.
    for (role, token) in [
        ("acp-bridge", acp.secret.as_str()),
        ("mcp-bridge", mcp.secret.as_str()),
        ("component", module.as_str()),
        ("creative", creative.as_str()),
    ] {
        for (method, path) in [
            ("POST", "demo/content/item-1/download"),
            ("POST", "demo/content/item-1/cancel"),
            ("DELETE", "demo/content/item-1"),
        ] {
            let res = call(token, method, path).await.unwrap();
            assert_eq!(res.status(), StatusCode::FORBIDDEN, "{role} {path}");
            assert_eq!(
                json(res).await["error"]["code"],
                "forbidden",
                "{role} {path}"
            );
        }
    }
    assert!(file.exists());

    // The shell: everyday download and cancel; 404 for whatever is not declared.
    for (path, expected) in [
        ("demo/content/item-1/download", StatusCode::OK),
        ("demo/content/item-1/cancel", StatusCode::OK),
        ("demo/content/nope/download", StatusCode::NOT_FOUND),
        ("demo/content/nope/cancel", StatusCode::NOT_FOUND),
        ("plain/content/item-1/download", StatusCode::NOT_FOUND),
        ("absent/content/item-1/download", StatusCode::NOT_FOUND),
    ] {
        let res = call(&shell.secret, "POST", path).await.unwrap();
        assert_eq!(res.status(), expected, "{path}");
        if expected == StatusCode::NOT_FOUND {
            assert_eq!(json(res).await["error"]["code"], "not_found", "{path}");
        }
    }
    for path in ["plain/content", "absent/content"] {
        let res = call(&shell.secret, "GET", path).await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{path}");
    }

    // Removal is elevated: the shell needs presence, the host may.
    let remove = call(&shell.secret, "DELETE", "demo/content/item-1")
        .await
        .unwrap();
    assert_eq!(remove.status(), StatusCode::FORBIDDEN);
    assert_eq!(json(remove).await["error"]["code"], "presence_required");
    assert!(file.exists());
    for path in ["demo/content/nope", "plain/content/item-1"] {
        let res = call(&host, "DELETE", path).await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let removed = call(&host, "DELETE", "demo/content/item-1").await.unwrap();
    assert_eq!(removed.status(), StatusCode::OK);
    let removed = json(removed).await;
    assert_eq!(removed["items"][0]["installed"], false);
    assert_eq!(removed["needs_restart"], true);
    assert!(!file.exists());

    // The routes that predate these are gone, even for the host; the generic
    // collection next to them still answers.
    for (method, path) in [
        ("GET", "demo/packs"),
        ("POST", "demo/packs/item-1/download"),
        ("POST", "demo/packs/item-1/cancel"),
        ("DELETE", "demo/packs/item-1"),
    ] {
        let res = call(&host, method, path).await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{method} {path}");
    }
    let still = call(&host, "GET", "demo/content").await.unwrap();
    assert_eq!(still.status(), StatusCode::OK);

    // None of it installed or started the component.
    assert_eq!(
        registry.get("demo").unwrap().status().state,
        ComponentState::Absent
    );
}

#[test]
fn error_codes_follow_the_contract() {
    let status = |e: ContentError| {
        let res = respond(Err(e), false);
        res.status()
    };
    assert_eq!(status(ContentError::NotDeclared), StatusCode::NOT_FOUND);
    assert_eq!(
        status(ContentError::UnknownItem("x".into())),
        StatusCode::NOT_FOUND
    );
    assert_eq!(status(ContentError::Busy), StatusCode::CONFLICT);
    assert_eq!(
        status(ContentError::ShuttingDown),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        status(ContentError::Io(std::io::Error::other("disk"))),
        StatusCode::INTERNAL_SERVER_ERROR
    );
}

#[tokio::test]
async fn error_bodies_carry_the_generic_codes() {
    for (error, code) in [
        (ContentError::Busy, "content_download_in_progress"),
        (ContentError::ShuttingDown, "shutting_down"),
        (
            ContentError::Io(std::io::Error::other("disk")),
            "content_storage_failed",
        ),
    ] {
        assert_eq!(
            json(respond(Err(error), false)).await["error"]["code"],
            code
        );
    }
}

#[test]
fn removal_summary_names_only_well_formed_ids() {
    assert_eq!(
        elevation_summary("/api/v1/components/demo/content/item-1").as_deref(),
        Some("remove content item-1 from the demo component")
    );
    for bad in [
        "/api/v1/components/demo/content/",
        "/api/v1/components//content/item-1",
        "/api/v1/components/demo/content/a/b",
        "/api/v1/components/demo/content/A",
        "/api/v1/components/de mo/content/a",
        "/api/v1/components/demo/install",
    ] {
        assert!(elevation_summary(bad).is_none(), "{bad}");
    }
}
