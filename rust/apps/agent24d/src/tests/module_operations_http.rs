//! Declared module operations at the HTTP boundary (COMPONENT-SPEC-v1 甲.6 #8).
//!
//! A fixture domain package `notes` declares a closed table. The module side is
//! an in-process echo router that answers with the `KernelCaller` the auth
//! middleware attached; the proxy's own header write is tested in
//! `agent24-os-proto` (`kernel_caller_header_replaces_a_forged_one`).
#![allow(clippy::unwrap_used)]
use super::*;
use crate::capabilities::{
    first_party::{body_digest, test_peer},
    presence::*,
};
use crate::enroll_api::{BridgeRole, ElevateRequest, EnrollAuthority};
use http_body_util::BodyExt;
use tower::ServiceExt;

const NOTES_YAML: &str = "name: notes\nversion: \"0.1.0\"\nroute_namespace: /api/v1/notes\n\
     event_module: notes\ndata_dir: ~/.agent24/os/notes/\nkernel_capabilities: []\n\
     impl_kind: out_of_process_provider\nspawn:\n  command: bin/notes\n\
     min_daemon_protocol: 5\noperations:\n\
     \x20 - {name: notes.list, method: GET, path: /items, access: read}\n\
     \x20 - {name: notes.get, method: GET, path: \"/items/{id}\", access: read}\n\
     \x20 - {name: notes.create, method: POST, path: /items, access: write}\n\
     \x20 - {name: notes.purge, method: DELETE, path: \"/items/{id}\", access: confirm, summary: 永久删除一条笔记}\n\
     \x20 - {name: notes.wipe, method: POST, path: /wipe, access: confirm, summary: 清空全部笔记}\n\
     \x20 - {name: notes.archive, method: POST, path: \"/items/{id}\", access: write}\n\
     \x20 - {name: notes.erase, method: POST, path: /items/erase, access: confirm, summary: 抹掉全部笔记}\n";

struct Allow;
#[async_trait::async_trait]
impl PresenceProvider for Allow {
    async fn confirm(&self, _req: PresenceRequest, _cancel: CancellationToken) -> PresenceOutcome {
        PresenceOutcome::Allowed
    }
}

fn report(name: &str, operations: bool) -> crate::domain::MountReport {
    let d9 = operations.then(|| {
        let manifest = agent24_domain::DomainOsManifest::from_yaml(NOTES_YAML).unwrap();
        crate::component_manifest::OsD9::from_manifest(&manifest)
    });
    crate::domain::MountReport {
        name: name.into(),
        namespace: format!("/api/v1/{name}"),
        version: "0.1.0".into(),
        enabled_at_start: Some(true),
        outcome: crate::domain::MountOutcome::Mounted,
        granted: Vec::new(),
        resources: crate::domain::ResourceStatus::NotChecked,
        d9,
    }
}

/// `notes` declares a table; `plain` declares none.
fn with_modules(state: &mut AppState) -> crate::capabilities::delegation::ModuleSurface {
    state.os_reports = Arc::new(vec![report("notes", true), report("plain", false)]);
    state.module_namespaces = Arc::new(BTreeSet::from([
        "/api/v1/notes".to_owned(),
        "/api/v1/plain".to_owned(),
    ]));
    let surface = crate::capabilities::delegation::ModuleSurface {
        name: "notes".into(),
        version: "0.1.0".into(),
        namespace: "/api/v1/notes".into(),
        routes_sha256: body_digest(b"ANY /api/v1/notes"),
    };
    state.module_surfaces = Arc::new(vec![surface.clone()]);
    surface
}

async fn echo(request: Request<Body>) -> Response {
    let caller = request
        .extensions()
        .get::<agent24_os_proto::proxy::KernelCaller>()
        .map(|caller| caller.0.clone());
    axum::Json(serde_json::json!({ "caller": caller, "path": request.uri().path() }))
        .into_response()
}

fn modules() -> Router {
    Router::new()
        .nest("/api/v1/notes", Router::new().fallback(echo))
        .nest("/api/v1/plain", Router::new().fallback(echo))
}

fn request(token: &str, method: &str, path: &str, grant: Option<&str>) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(
            "x-a24-caller",
            "shell; audience=product_host; assurance=elevated",
        );
    if let Some(grant) = grant {
        request = request.header("X-Agent24-Elevation", grant);
    }
    request.body(Body::empty()).unwrap()
}

async fn json(response: Response) -> (StatusCode, serde_json::Value) {
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn call(
    router: &Router,
    token: &str,
    method: &str,
    path: &str,
) -> (StatusCode, serde_json::Value) {
    json(
        router
            .clone()
            .oneshot(request(token, method, path, None))
            .await
            .unwrap(),
    )
    .await
}

async fn shell_state() -> (AppState, String, String, tempfile::TempDir) {
    let (mut state, host) = tests::capability_state().await;
    let dir = tempfile::tempdir().unwrap();
    state.delegations =
        Arc::new(crate::capabilities::delegation::Delegations::open(dir.path()).unwrap());
    state.presence_provider = Some(Arc::new(Allow));
    let shell = state
        .first_party
        .as_ref()
        .unwrap()
        .issue(&test_peer("daemon-test"))
        .unwrap()
        .secret
        .to_string();
    (state, host, shell, dir)
}

async fn grant(state: &AppState, shell: &str, method: &str, path: &str) -> String {
    let store = state.capabilities.as_ref().unwrap();
    let id = store
        .authenticate_bearer(shell, crate::capabilities::unix_now())
        .unwrap()
        .claims
        .capability_id;
    let (tx, _rx) = tokio::sync::oneshot::channel();
    state
        .first_party
        .as_ref()
        .unwrap()
        .elevate(
            &test_peer("daemon-test"),
            &id,
            ElevateRequest {
                method: method.into(),
                path: path.into(),
                body_sha256: body_digest(b""),
                client_summary: "ignored".into(),
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .secret
        .to_string()
}

/// ① closed table, `_a24/*` untouched; ⑤ caller value and the forged header.
#[tokio::test]
async fn undeclared_paths_are_404_and_declared_reads_carry_the_caller() {
    let (mut state, host, shell, _dir) = shell_state().await;
    with_modules(&mut state);
    let router = build_router_with_modules(state, modules());
    for (method, path) in [
        ("GET", "/api/v1/notes/secret"),
        ("GET", "/api/v1/notes/items/1/2"),
        ("PUT", "/api/v1/notes/items/1"),
        ("GET", "/api/v1/notes"),
        // A segment the proxy refuses matches nothing, not `{id}`.
        ("GET", "/api/v1/notes/items/%2e%2e"),
        ("GET", "/api/v1/notes/items/%zz"),
    ] {
        for token in [&host, &shell] {
            let (status, body) = call(&router, token, method, path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
            assert_eq!(
                body["error"]["code"], "operation_not_declared",
                "{method} {path}"
            );
        }
    }
    // The kernel's own prefix stays on the old decision (the proxy refuses it).
    let (status, body) = call(&router, &host, "GET", "/api/v1/notes/_a24/scheduler/fired").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Declared read: a shell calls it directly. The client's forged caller is gone.
    let (status, body) = call(&router, &shell, "GET", "/api/v1/notes/items/7").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["caller"],
        "shell; audience=first_party_shell; assurance=everyday; op=notes.get"
    );
    let (_, body) = call(&router, &host, "GET", "/api/v1/notes/items").await;
    assert_eq!(
        body["caller"],
        "shell; audience=product_host; assurance=everyday; op=notes.list"
    );
}

#[tokio::test]
async fn delete_declared_as_read_needs_delegation_for_trusted_team_and_market() {
    use crate::domain::{Build, Installed, Package};
    let yaml = NOTES_YAML.replace("access: confirm, summary: 永久删除一条笔记", "access: read");
    let path = "/api/v1/notes/items/7";
    for source in ["development", "trusted_team", "market"] {
        let dev = source == "development";
        let (mut state, _, shell, dir) = shell_state().await;
        let surface = with_modules(&mut state);
        let market = if source == "market" {
            use agent24_os_packages::{discovery, install, test_support};
            let src = dir.path().join("source");
            std::fs::create_dir(&src).unwrap();
            std::fs::write(
                src.join("domain-os.yml"),
                yaml.replace("bin/notes", "bin/run"),
            )
            .unwrap();
            test_support::seal_exit_stub(&src, "bin/run").unwrap();
            let signer = test_support::MarketSigner::generate().unwrap();
            let mut signed = signer.entry(&src, 1).unwrap();
            signed["permissions"] = serde_json::json!({"notes.purge": "write", "notes.get": "read", "notes.archive": "confirm"});
            signed["sandbox"] = serde_json::json!(["mach:audio"]);
            let mut policy = test_support::signature_policy();
            policy.market = policy.market.with_test_keys(vec![signer.public_key()]);
            policy.market.record = Some(dir.path().join(agent24_os_packages::market::FILE_NAME));
            let packages = dir.path().join("packages");
            install::install_with_entry(&src, &packages, &policy, &signer.sign(signed).unwrap())
                .unwrap();
            let mut scan = discovery::scan_with_policy(&packages, &Default::default(), &policy);
            assert!(scan.refused.is_empty(), "{:?}", scan.refused);
            Some(scan.found.remove(0))
        } else {
            None
        };
        let package = Package {
            manifest: market
                .as_ref()
                .map(|p| p.manifest.clone())
                .unwrap_or_else(|| agent24_domain::DomainOsManifest::from_yaml(&yaml).unwrap()),
            dir: market
                .as_ref()
                .map(|p| p.dir.clone())
                .unwrap_or_else(|| dir.path().join("notes")),
            digest: market
                .as_ref()
                .map(|p| p.digest.clone())
                .unwrap_or_else(|| agent24_os_proto::manifest::manifest_digest(yaml.as_bytes())),
            signing_team: (!dev).then(|| "TEAM123456".into()),
            market: market.and_then(|p| p.market),
            first_party: Default::default(),
            dev,
        };
        let table = crate::package_permissions::PermissionTable::for_package(&package).unwrap();
        if source == "market" {
            assert_eq!(table.host.sandbox.mach_groups, ["audio"]);
            assert!(table.host.reads.is_none());
            assert_eq!(
                table.access("notes.get"),
                agent24_domain::operation::OperationAccess::Read
            );
            assert_eq!(
                table.access("notes.archive"),
                agent24_domain::operation::OperationAccess::Confirm
            );
            assert_eq!(
                table.access("unreviewed"),
                agent24_domain::operation::OperationAccess::Write
            );
            assert!(package.first_party_identity().is_none());
        }
        let entry = Installed {
            name: "notes".into(),
            version: "0.1.0".into(),
            build: Build::Package(Box::new(package)),
        };
        // Use the mounter's report with the echo router in place of a child process.
        let (_, reports) =
            crate::domain::tests::mount(&[entry], dir.path(), &Default::default()).await;
        state.os_reports = Arc::new(reports);
        let response = crate::os_routes::render_at(&state, Some(dir.path().join("os.json")));
        let (_, list) = json(response).await;
        assert_eq!(list["modules"][0]["source"], source, "{list}");
        let purge = &list["modules"][0]["operations"][3];
        assert_eq!(
            purge["access"],
            if dev { "read" } else { "write" },
            "{list}"
        );
        let router = build_router_with_modules(state.clone(), modules());
        let (status, body) = call(&router, &shell, "DELETE", path).await;
        if dev {
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(
                body["caller"],
                "shell; audience=first_party_shell; assurance=everyday; op=notes.purge"
            );
        } else {
            assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
            assert_eq!(body["error"]["code"], "module_delegation_required");
            state.delegations.establish(&surface).unwrap();
            let (status, body) = call(&router, &shell, "DELETE", path).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(
                body["caller"],
                "shell; audience=first_party_shell; assurance=delegated; op=notes.purge"
            );
        }
    }
}

/// ② `write` needs the delegation for a shell, not for ProductHost.
#[tokio::test]
async fn declared_write_needs_delegation_for_a_shell() {
    let (mut state, host, shell, _dir) = shell_state().await;
    let surface = with_modules(&mut state);
    let router = build_router_with_modules(state.clone(), modules());
    let (status, body) = call(&router, &shell, "POST", "/api/v1/notes/items").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "module_delegation_required");
    let (status, body) = call(&router, &host, "POST", "/api/v1/notes/items").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["caller"],
        "shell; audience=product_host; assurance=everyday; op=notes.create"
    );
    state.delegations.establish(&surface).unwrap();
    let (status, body) = call(&router, &shell, "POST", "/api/v1/notes/items").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["caller"],
        "shell; audience=first_party_shell; assurance=delegated; op=notes.create"
    );
}

/// ③ `confirm` needs presence each call; a grant does not move to another operation.
#[tokio::test]
async fn declared_confirm_needs_a_one_time_grant_bound_to_the_request() {
    let (mut state, host, shell, _dir) = shell_state().await;
    let surface = with_modules(&mut state);
    // Delegation does not stand in for presence.
    state.delegations.establish(&surface).unwrap();
    let router = build_router_with_modules(state.clone(), modules());
    let path = "/api/v1/notes/items/9";
    let (status, body) = call(&router, &shell, "DELETE", path).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "presence_required");
    assert_eq!(body["error"]["operation"], "ModuleConfirm");

    let secret = grant(&state, &shell, "DELETE", path).await;
    // Not to another declared confirm operation, nor to the same one on another id.
    for (method, other) in [
        ("POST", "/api/v1/notes/wipe"),
        ("DELETE", "/api/v1/notes/items/10"),
    ] {
        let (status, body) = json(
            router
                .clone()
                .oneshot(request(&shell, method, other, Some(&secret)))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{other}");
        assert_eq!(body["error"]["code"], "elevation_invalid", "{other}");
    }
    let (status, body) = json(
        router
            .clone()
            .oneshot(request(&shell, "DELETE", path, Some(&secret)))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["caller"],
        "shell; audience=first_party_shell; assurance=elevated; op=notes.purge"
    );
    // One time only.
    let (status, body) = json(
        router
            .clone()
            .oneshot(request(&shell, "DELETE", path, Some(&secret)))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "elevation_invalid");
    // ProductHost is the host's own authority.
    let (status, body) = call(&router, &host, "DELETE", path).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["caller"],
        "shell; audience=product_host; assurance=elevated; op=notes.purge"
    );
}

/// The dialog text is the kernel's: module, declared summary, method and path.
#[tokio::test]
async fn confirm_dialog_text_comes_from_the_declaration() {
    struct Capture(std::sync::Mutex<Vec<String>>);
    #[async_trait::async_trait]
    impl PresenceProvider for Capture {
        async fn confirm(&self, req: PresenceRequest, _: CancellationToken) -> PresenceOutcome {
            self.0.lock().unwrap().push(req.summary);
            PresenceOutcome::Allowed
        }
    }
    let (mut state, _host, shell, _dir) = shell_state().await;
    with_modules(&mut state);
    let capture = Arc::new(Capture(std::sync::Mutex::new(Vec::new())));
    state.presence_provider = Some(capture.clone());
    let router = build_router_with_modules(state.clone(), modules());
    call(&router, &shell, "POST", "/api/v1/notes/wipe").await;
    grant(&state, &shell, "POST", "/api/v1/notes/wipe").await;
    let seen = capture.0.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert!(
        seen[0].ends_with("wants to: notes: 清空全部笔记 (POST \"/api/v1/notes/wipe\")"),
        "{}",
        seen[0]
    );
}

/// ④ bridges and component tokens are refused on a declared read.
#[tokio::test]
async fn bridge_and_component_tokens_cannot_call_a_declared_read() {
    use crate::capabilities::{Audience, Operation, unix_now};
    let (mut state, _host, shell, _dir) = shell_state().await;
    with_modules(&mut state);
    let authority = state.first_party.as_ref().unwrap();
    let store = state.capabilities.as_ref().unwrap();
    let mut tokens = Vec::new();
    for role in [BridgeRole::Acp, BridgeRole::Mcp] {
        let mut peer = test_peer("daemon-test");
        peer.bridge = Some(role);
        tokens.push((
            format!("{role:?}"),
            authority.issue(&peer).unwrap().secret.to_string(),
        ));
    }
    let mut claims = store
        .authenticate_bearer(&shell, unix_now())
        .unwrap()
        .claims;
    claims.capability_id = "component".into();
    claims.audience = Audience::ComponentRuntime;
    claims.component_id = Some("wechat-bridge".into());
    claims.first_party = None;
    claims.allowed_operations = [Operation::ModuleRoute, Operation::ModuleConfirm].into();
    tokens.push((
        "component".into(),
        store.insert(claims).unwrap().into_bearer_parts().0,
    ));
    let router = build_router_with_modules(state.clone(), modules());
    for (name, token) in &tokens {
        for (method, path) in [
            ("GET", "/api/v1/notes/items"),
            ("POST", "/api/v1/notes/wipe"),
        ] {
            let (status, body) = call(&router, token, method, path).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{name} {path}");
            assert_eq!(body["error"]["code"], "forbidden", "{name} {path}");
        }
    }
}

/// ⑥ a module without a table: whole namespace everyday, writes need delegation.
#[tokio::test]
async fn a_module_without_a_table_is_unchanged() {
    let (mut state, host, shell, _dir) = shell_state().await;
    with_modules(&mut state);
    let router = build_router_with_modules(state, modules());
    let (status, body) = call(&router, &shell, "GET", "/api/v1/plain/anything/at/all").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["caller"],
        "shell; audience=first_party_shell; assurance=everyday"
    );
    let (status, body) = call(&router, &shell, "POST", "/api/v1/plain/x").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "module_delegation_required");
    let (status, _) = call(&router, &host, "DELETE", "/api/v1/plain/x").await;
    assert_eq!(status, StatusCode::OK);
}

/// Legacy token: the table is still closed and `confirm` is unavailable.
#[tokio::test]
async fn legacy_mode_keeps_the_table_closed_and_refuses_confirm() {
    let mut state = tests::state().await;
    with_modules(&mut state);
    let router = build_router_with_modules(state, modules());
    let (status, body) = call(&router, "testtoken", "GET", "/api/v1/notes/secret").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "operation_not_declared");
    let (status, body) = call(&router, "testtoken", "DELETE", "/api/v1/notes/items/1").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "elevation_unavailable");
    let (status, body) = call(&router, "testtoken", "POST", "/api/v1/notes/items").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["caller"],
        "shell; audience=legacy; assurance=everyday; op=notes.create"
    );
    let (_, body) = call(&router, "testtoken", "GET", "/api/v1/plain/x").await;
    assert_eq!(body["caller"], "shell; audience=legacy; assurance=everyday");
}

/// ⑧ `GET /api/v1/os` returns the table; `null` for a module without one.
#[tokio::test]
async fn os_list_returns_the_declared_operations() {
    let (mut state, host, _shell, dir) = shell_state().await;
    with_modules(&mut state);
    let response = crate::os_routes::render_at(&state, Some(dir.path().join("os.json")));
    let (status, body) = json(response).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let modules = body["modules"].as_array().unwrap();
    let notes = modules.iter().find(|m| m["name"] == "notes").unwrap();
    let plain = modules.iter().find(|m| m["name"] == "plain").unwrap();
    assert!(plain["operations"].is_null(), "{plain}");
    assert_eq!(notes["operations"].as_array().unwrap().len(), 7);
    assert_eq!(
        notes["operations"][3],
        serde_json::json!({
            "name": "notes.purge", "method": "DELETE", "path": "/items/{id}",
            "access": "confirm", "summary": "永久删除一条笔记"
        })
    );
    assert_eq!(
        notes["operations"][0],
        serde_json::json!({"name": "notes.list", "method": "GET", "path": "/items", "access": "read"})
    );
    let _ = host;
}

/// B1: a percent-encoded spelling of a `confirm` literal is still `confirm`,
/// not its same-shaped `{param}` sibling (`write`).
#[tokio::test]
async fn an_encoded_confirm_path_is_not_downgraded_to_its_param_sibling() {
    let (mut state, _host, shell, _dir) = shell_state().await;
    let surface = with_modules(&mut state);
    state.delegations.establish(&surface).unwrap();
    let router = build_router_with_modules(state, modules());
    // Positive control: the `{id}` sibling is a delegated write.
    let (status, body) = call(&router, &shell, "POST", "/api/v1/notes/items/7").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["caller"],
        "shell; audience=first_party_shell; assurance=delegated; op=notes.archive"
    );
    for path in [
        "/api/v1/notes/items/erase",
        "/api/v1/notes/items/%65rase",
        "/api/v1/notes/items/%45RASE",
        "/api/v1/notes/items/%2565rase",
        "/api/v1/notes/items/erase;v=1",
        "/api/v1/notes/items/erase.",
        "/api/v1/notes//items/erase/",
    ] {
        let (status, body) = call(&router, &shell, "POST", path).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path} {body}");
        assert_eq!(body["error"]["code"], "presence_required", "{path}");
    }
}
