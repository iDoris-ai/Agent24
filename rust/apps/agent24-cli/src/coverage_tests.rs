#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use crate::*;
    use serde_json::{Value, json};

    // 请求读到完整 body 后才回应，避免只验证 headers 而漏掉实际写入参数。
    fn stub(status: &str, response: &str) -> (Endpoint, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let status = status.to_owned();
        let response = response.to_owned();
        let hit = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut bytes = Vec::new();
            loop {
                let mut buf = [0; 4096];
                let n = socket.read(&mut buf).unwrap();
                assert_ne!(n, 0);
                bytes.extend_from_slice(&buf[..n]);
                if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
                    let len = headers
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .map(|s| s.trim().parse::<usize>().unwrap())
                        .unwrap_or(0);
                    if bytes.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            write!(socket, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
            String::from_utf8(bytes).unwrap()
        });
        (
            Endpoint {
                base: format!("http://127.0.0.1:{port}"),
                token: "test-host".into(),
                child: None,
                session: None,
            },
            hit,
        )
    }

    async fn comm_case(args: &[&str], line: &str, body: Option<Value>) {
        let mut argv = vec!["agent24", "comm"];
        argv.extend_from_slice(args);
        argv.push("--json");
        let Command::Comm { action, json } = Cli::try_parse_from(argv).unwrap().command else {
            panic!()
        };
        assert!(json);
        let (method, path, payload) = comm_request(action).unwrap();
        let response = r#"{"ok":true,"data":{"state":"pending"}}"#;
        let (ep, hit) = stub("200 OK", response);
        let out = execute_comm(
            &ep,
            method,
            &path,
            &mut CommRequestBody(payload),
            Duration::from_secs(5),
            json,
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&out).unwrap(),
            serde_json::from_str::<Value>(response).unwrap()
        );
        let raw = hit.join().unwrap();
        assert_eq!(raw.lines().next().unwrap(), line);
        assert!(
            raw.to_ascii_lowercase()
                .contains("authorization: bearer test-host")
        );
        let text = raw.split_once("\r\n\r\n").unwrap().1;
        assert_eq!(
            if text.is_empty() {
                None
            } else {
                Some(serde_json::from_str::<Value>(text).unwrap())
            },
            body
        );
    }

    macro_rules! comm_case {
        ($name:ident, $args:expr, $line:literal, $body:expr) => {
            #[tokio::test]
            async fn $name() {
                comm_case($args, $line, $body).await;
            }
        };
    }
    comm_case!(
        contact_rename,
        &["contact", "rename", "a/b", "new name"],
        "PATCH /api/v1/comm/contact/a%2Fb HTTP/1.1",
        Some(json!({"nickname":"new name"}))
    );
    comm_case!(
        contact_remove,
        &["contact", "remove", "a b"],
        "DELETE /api/v1/comm/contact/a%20b HTTP/1.1",
        None
    );
    fn parsed_os(args: &[&str]) -> OsAction {
        let mut argv = vec!["agent24", "os"];
        argv.extend_from_slice(args);
        let Command::Os { action } = Cli::try_parse_from(argv).unwrap().command else {
            panic!("os subcommand")
        };
        action
    }

    #[tokio::test]
    async fn adopt_and_bundled_install_post_an_empty_object_on_the_real_path() {
        let cases = [
            (
                LatePackage::Adopt,
                "sin90",
                "POST /api/v1/os/sin90/adopt HTTP/1.1",
                r#"{"status":"registered","activation":"live"}"#,
            ),
            (
                LatePackage::Install,
                "documents",
                "POST /api/v1/os/documents/bundled-install HTTP/1.1",
                r#"{"status":"installed","name":"documents"}"#,
            ),
        ];
        for (kind, name, line, response) in cases {
            let (method, path, body, canonical) = late_package_request(kind, name).unwrap();
            assert_eq!(canonical, name);
            assert_eq!(body, b"{}");
            let (mut ep, hit) = stub("200 OK", response);
            if matches!(kind, LatePackage::Install) {
                ep.session = Some(Box::new(crate::enroll::Session::for_test(
                    tokio::net::UnixStream::pair().unwrap().0,
                )));
            }
            let token = ep.token().to_owned();
            let reply =
                send_elevating(&ep, method, &path, Some(body), Duration::from_secs(5), true)
                    .await
                    .map_err(|error| error.parts().1)
                    .unwrap();
            let raw = hit.join().unwrap();
            assert_eq!(raw.lines().next().unwrap(), line);
            assert!(
                raw.to_ascii_lowercase()
                    .contains(&format!("authorization: bearer {token}"))
            );
            assert!(
                raw.to_ascii_lowercase()
                    .contains("content-type: application/json")
            );
            assert_eq!(raw.split_once("\r\n\r\n").unwrap().1, "{}");
            let value = reply.json::<Value>().await.unwrap();
            consume_late_package(kind, &canonical, &value).unwrap();
        }
    }

    #[test]
    fn installed_package_with_failed_activation_points_to_adopt() {
        let body =
            serde_json::json!({"status":"installed","name":"documents","activation":"retryable"});
        let message = consume_late_package(LatePackage::Install, "documents", &body).unwrap_err();
        assert!(message.contains("was installed"));
        assert!(message.contains("agent24 os adopt documents"));
    }

    #[test]
    fn a_valid_module_name_builds_its_path_and_anything_else_builds_no_request() {
        for (name, adopt, install) in [
            (
                "some-pkg_2",
                "/api/v1/os/some-pkg_2/adopt",
                "/api/v1/os/some-pkg_2/bundled-install",
            ),
            ("x", "/api/v1/os/x/adopt", "/api/v1/os/x/bundled-install"),
        ] {
            let (_, path, _, canonical) = late_package_request(LatePackage::Adopt, name).unwrap();
            assert_eq!((path.as_str(), canonical.as_str()), (adopt, name));
            let (_, path, _, _) = late_package_request(LatePackage::Install, name).unwrap();
            assert_eq!(path, install);
        }
        for name in ["", "a/../b", "UPPER", "pkg ", "pkg/adopt", "..", "pkg?x=1"] {
            for kind in [LatePackage::Adopt, LatePackage::Install] {
                let err = late_package_request(kind, name).unwrap_err();
                assert!(err.contains("module name"), "{name}: {err}");
            }
        }
        assert!(Cli::try_parse_from(["agent24", "os", "adopt"]).is_err());
        assert!(Cli::try_parse_from(["agent24", "os", "bundled-install"]).is_err());
        assert!(matches!(
            parsed_os(&["adopt", "sin90"]),
            OsAction::Adopt { name } if name == "sin90"
        ));
        assert!(matches!(
            parsed_os(&["bundled-install", "forms"]),
            OsAction::BundledInstall { name } if name == "forms"
        ));
    }

    #[test]
    fn contact_edit_requires_all_positionals() {
        for args in [
            vec!["contact", "rename", "bob"],
            vec!["contact", "remove"],
            vec!["contact", "remove", "bob", "extra"],
        ] {
            let mut argv = vec!["agent24", "comm"];
            argv.extend(args);
            assert!(Cli::try_parse_from(argv).is_err());
        }
    }
    comm_case!(
        history,
        &["history", "--as", "a b", "--limit", "12"],
        "GET /api/v1/comm/history?as=a%20b&limit=12 HTTP/1.1",
        None
    );
    comm_case!(
        outbox,
        &["outbox", "list", "--failed-only"],
        "GET /api/v1/comm/outbox?failed_only=true HTTP/1.1",
        None
    );
    comm_case!(
        groups_list,
        &["groups", "list", "--identity", "a b"],
        "GET /api/v1/comm/groupchat?identity=a%20b HTTP/1.1",
        None
    );
    comm_case!(
        groups_create,
        &[
            "groups",
            "create",
            "小组",
            "npub1",
            "npub2",
            "--identity",
            "alice"
        ],
        "POST /api/v1/comm/groupchat HTTP/1.1",
        Some(json!({"name":"小组","invitees":["npub1","npub2"],"identity":"alice"}))
    );
    comm_case!(
        groups_members,
        &["groups", "members", "a/b"],
        "GET /api/v1/comm/groupchat/a%2Fb/members HTTP/1.1",
        None
    );
    comm_case!(
        groups_invites,
        &["groups", "invites", "g1"],
        "GET /api/v1/comm/groupchat/g1/invites HTTP/1.1",
        None
    );
    comm_case!(
        groups_messages,
        &[
            "groups",
            "messages",
            "g1",
            "--before-id",
            "a/b",
            "--limit",
            "10"
        ],
        "GET /api/v1/comm/groupchat/g1/messages?limit=10&before_id=a%2Fb HTTP/1.1",
        None
    );
    comm_case!(
        groups_send,
        &[
            "groups",
            "send",
            "g1",
            "你好",
            "--logical-id",
            "0123456789abcdef0123456789abcdef",
            "--max-retries",
            "3"
        ],
        "POST /api/v1/comm/groupchat/g1/messages HTTP/1.1",
        Some(
            json!({"body":"你好","logical_id":"0123456789abcdef0123456789abcdef","max_retries":3})
        )
    );
    comm_case!(
        groups_status,
        &["groups", "status", "g1", "l1"],
        "GET /api/v1/comm/groupchat/g1/messages/l1 HTTP/1.1",
        None
    );
    comm_case!(
        groups_retry,
        &["groups", "retry", "g1", "l1", "--recipient", "npub1"],
        "POST /api/v1/comm/groupchat/g1/messages/l1/retry HTTP/1.1",
        Some(json!({"recipient":"npub1"}))
    );
    comm_case!(
        groups_accept,
        &["groups", "accept", "i1", "--identity", "alice"],
        "POST /api/v1/comm/groupchat/invites/i1/accept HTTP/1.1",
        Some(json!({"identity":"alice"}))
    );

    #[tokio::test]
    async fn group_partial_error_keeps_delivery_report() {
        let (ep, hit) = stub(
            "502 Bad Gateway",
            r#"{"ok":false,"error":"partial","message":"failed","data":{"logical_id":"l1","recipients":[{"state":"failed"}]}}"#,
        );
        let err = execute_comm(
            &ep,
            reqwest::Method::POST,
            "/api/v1/comm/groupchat/g1/messages",
            &mut CommRequestBody(Some(json!({"body":"hi"}))),
            Duration::from_secs(5),
            true,
        )
        .await
        .unwrap_err();
        assert!(
            err.contains("partial") && err.contains("l1") && err.contains("recipients"),
            "{err}"
        );
        hit.join().unwrap();
    }

    #[test]
    fn groups_reject_missing_arguments_and_conflicting_cursors() {
        for args in [
            vec!["groups", "create", "g1"],
            vec!["groups", "send", "g1"],
            vec!["groups", "accept"],
            vec![
                "groups",
                "messages",
                "g1",
                "--before-id",
                "b",
                "--after-id",
                "a",
            ],
        ] {
            let mut argv = vec!["agent24", "comm"];
            argv.extend(args);
            assert!(Cli::try_parse_from(argv).is_err());
        }
    }

    async fn tool_case(args: &[&str], line: &str, body: Option<Value>, status: &str) {
        let mut argv = vec!["agent24", "module-consents"];
        argv.extend_from_slice(args);
        argv.push("--json");
        let Command::ModuleConsents { action } = Cli::try_parse_from(argv).unwrap().command else {
            panic!()
        };
        let (ep, hit) = stub(status, r#"{"status":"granted"}"#);
        let out = module_tools::execute(&ep, action).await;
        if status.starts_with("200") {
            assert_eq!(out.unwrap(), r#"{"status":"granted"}"#);
        } else {
            assert!(out.unwrap_err().contains(status));
        }
        let raw = hit.join().unwrap();
        assert_eq!(raw.lines().next().unwrap(), line);
        assert!(
            raw.to_ascii_lowercase()
                .contains("authorization: bearer test-host")
        );
        let text = raw.split_once("\r\n\r\n").unwrap().1;
        assert_eq!(
            if text.is_empty() {
                None
            } else {
                Some(serde_json::from_str::<Value>(text).unwrap())
            },
            body
        );
    }

    #[tokio::test]
    async fn module_card() {
        tool_case(
            &["card", "a/b", "t?"],
            "GET /api/v1/module-consents/modules/a%2Fb/tools/t%3F/card HTTP/1.1",
            None,
            "200 OK",
        )
        .await;
    }
    #[tokio::test]
    async fn module_decide() {
        tool_case(&["decide", "m1", "t1", "granted", "--fingerprint", "fp", "--module-version", "1", "--artifact", "art", "--expires-at", "2026-11-01T00:00:00Z", "--resource", "file:f1"], "POST /api/v1/module-consents/modules/m1/tools/t1 HTTP/1.1", Some(json!({"decision":"granted","fingerprint":"fp","module_version":"1","artifact":"art","expires_at":"2026-11-01T00:00:00Z","resources":["file:f1"]})), "200 OK").await;
    }
    #[tokio::test]
    async fn module_card_preserves_forbidden() {
        tool_case(
            &["card", "m1", "t1"],
            "GET /api/v1/module-consents/modules/m1/tools/t1/card HTTP/1.1",
            None,
            "403 Forbidden",
        )
        .await;
    }
    #[tokio::test]
    async fn module_revoke() {
        tool_case(
            &["revoke", "m1"],
            "DELETE /api/v1/module-consents/modules/m1 HTTP/1.1",
            None,
            "200 OK",
        )
        .await;
    }
    #[tokio::test]
    async fn module_revoke_tool() {
        tool_case(
            &["revoke-tool", "m1", "t1"],
            "DELETE /api/v1/module-consents/modules/m1/tools/t1 HTTP/1.1",
            None,
            "200 OK",
        )
        .await;
    }
    #[tokio::test]
    async fn module_grant() {
        tool_case(
            &[
                "grant",
                "m1",
                "t1",
                "--fingerprint",
                "fp",
                "--module-version",
                "1",
                "--artifact",
                "art",
                "--expires-at",
                "2026-11-01T00:00:00Z",
                "--resource",
                "file:f1",
            ],
            "POST /api/v1/module-consents/modules/m1/tools HTTP/1.1",
            Some(json!({
                "tools":[{
                    "tool":"t1",
                    "fingerprint":"fp",
                    "module_version":"1",
                    "artifact":"art"
                }],
                "resources":["file:f1"],
                "expires_at":"2026-11-01T00:00:00Z"
            })),
            "200 OK",
        )
        .await;
    }

    #[tokio::test]
    async fn module_approval_decide() {
        let mut argv = vec![
            "agent24", "approval", "module", "decide", "a/b", "approved", "--json",
        ];
        let Command::Approval {
            action:
                query::ApprovalAction::Module {
                    action:
                        query::ModuleApprovalAction::Decide {
                            id,
                            decision,
                            json: true,
                        },
                },
        } = Cli::try_parse_from(&argv).unwrap().command
        else {
            panic!()
        };
        let (ep, hit) = stub("200 OK", r#"{"id":"a/b","decision":"approved"}"#);
        let out = query::decide_module_approval(&ep, &id, decision, true)
            .await
            .unwrap();
        assert_eq!(out, r#"{"id":"a/b","decision":"approved"}"#);
        let raw = hit.join().unwrap();
        assert_eq!(
            raw.lines().next().unwrap(),
            "POST /api/v1/module-approvals/a%2Fb HTTP/1.1"
        );
        assert!(
            raw.to_ascii_lowercase()
                .contains("authorization: bearer test-host")
        );
        let text = raw.split_once("\r\n\r\n").unwrap().1;
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            json!({"decision":"approved"})
        );
        argv[5] = "denied";
        assert!(Cli::try_parse_from(&argv).is_ok());
        argv[5] = "pending";
        assert!(Cli::try_parse_from(&argv).is_err());
    }

    #[tokio::test]
    async fn attached_enable_patches_enabled() {
        let (ep, hit) = stub("200 OK", r#"{"modules":[]}"#);
        let out = execute_attached_update(&ep, "agentear", true, true)
            .await
            .unwrap();
        assert_eq!(out, r#"{"modules":[]}"#);
        let raw = hit.join().unwrap();
        assert_eq!(
            raw.lines().next().unwrap(),
            "PATCH /api/v1/attached/agentear HTTP/1.1"
        );
        assert!(
            raw.to_ascii_lowercase()
                .contains("authorization: bearer test-host")
        );
        let text = raw.split_once("\r\n\r\n").unwrap().1;
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            json!({"enabled":true})
        );
    }

    #[test]
    fn os_command_defaults_to_an_empty_object() {
        assert!(matches!(
            parsed_os(&["command", "agentear", "speak"]),
            OsAction::Command { name, command, body }
                if name == "agentear" && command == "speak" && body == "{}"
        ));
        assert!(Cli::try_parse_from(["agent24", "os", "command", "agentear"]).is_err());
    }

    #[test]
    fn module_decide_requires_card_binding_and_a_known_decision() {
        assert!(
            Cli::try_parse_from([
                "agent24",
                "module-consents",
                "decide",
                "m1",
                "t1",
                "granted"
            ])
            .is_err()
        );
        let mut args = vec![
            "agent24",
            "module-consents",
            "decide",
            "m1",
            "t1",
            "unknown",
            "--fingerprint",
            "fp",
            "--module-version",
            "1",
            "--artifact",
            "art",
            "--expires-at",
            "2026-11-01T00:00:00Z",
        ];
        assert!(Cli::try_parse_from(&args).is_err());
        args[5] = "denied";
        assert!(Cli::try_parse_from(&args).is_ok());
    }

    /// Answers each connection in turn with the next response; returns the raw requests.
    fn stub_sequence(
        responses: Vec<(&str, &str)>,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let responses: Vec<(String, String)> = responses
            .into_iter()
            .map(|(status, body)| (status.to_owned(), body.to_owned()))
            .collect();
        let hits = std::thread::spawn(move || {
            responses
                .into_iter()
                .map(|(status, body)| {
                    let (mut socket, _) = listener.accept().unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .unwrap();
                    let mut bytes = Vec::new();
                    while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                        let mut buf = [0; 4096];
                        let n = socket.read(&mut buf).unwrap();
                        assert_ne!(n, 0);
                        bytes.extend_from_slice(&buf[..n]);
                    }
                    write!(socket, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                    String::from_utf8(bytes).unwrap()
                })
                .collect()
        });
        (base, hits)
    }

    #[tokio::test]
    async fn components_content_cli_uses_the_generic_routes() {
        let (base, hits) = stub_sequence(vec![
            ("200 OK", r#"{"items":[]}"#),
            (
                "202 Accepted",
                r#"{"download":{"item":"item-1","received_bytes":1,"total_bytes":2}}"#,
            ),
            ("200 OK", r#"{"items":[{"id":"item-1","installed":true}]}"#),
            ("200 OK", r#"{"items":[]}"#),
            ("200 OK", r#"{"items":[]}"#),
        ]);
        let ep = Endpoint {
            base,
            token: String::new(),
            child: None,
            session: None,
        };
        for args in [
            "list demo --json",
            "download demo item-1",
            "cancel demo item-1",
            "remove demo item-1",
        ] {
            let cli = Cli::try_parse_from(
                ["agent24", "components", "content"]
                    .into_iter()
                    .chain(args.split_whitespace()),
            )
            .unwrap();
            let Command::Components {
                action: ComponentsAction::Content { action, json },
            } = cli.command
            else {
                panic!()
            };
            component_content::execute(&ep, action, json).await.unwrap();
        }
        let requests = hits.join().unwrap();
        for (request, expected) in requests.iter().zip([
            "GET /api/v1/components/demo/content ",
            "POST /api/v1/components/demo/content/item-1/download ",
            "GET /api/v1/components/demo/content ",
            "POST /api/v1/components/demo/content/item-1/cancel ",
            "DELETE /api/v1/components/demo/content/item-1 ",
        ]) {
            assert!(request.starts_with(expected), "{request}");
        }
        for bad in [
            ["remove", "demo", "../other"],
            ["remove", "../other", "item-1"],
            ["download", "Demo", "item-1"],
        ] {
            let args = ["agent24", "components", "content"].into_iter().chain(bad);
            assert!(Cli::try_parse_from(args).is_err(), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn components_ensure_cli_posts_the_lease_and_release() {
        let (base, hits) = stub_sequence(vec![
            (
                "200 OK",
                r#"{"id":"demo","state":"starting","started":true,"lease":"l1","lease_ttl_seconds":150}"#,
            ),
            ("200 OK", r#"{"id":"demo","state":"ready","started":false}"#),
        ]);
        let ep = Endpoint {
            base,
            token: String::new(),
            child: None,
            session: None,
        };
        for args in ["demo --json", "demo --lease l1 --release"] {
            let cli = Cli::try_parse_from(
                ["agent24", "components", "ensure"]
                    .into_iter()
                    .chain(args.split_whitespace()),
            )
            .unwrap();
            let Command::Components {
                action:
                    ComponentsAction::Ensure {
                        id,
                        lease,
                        release,
                        json,
                    },
            } = cli.command
            else {
                panic!()
            };
            component_content::ensure(&ep, &id, lease.as_deref(), release, json)
                .await
                .unwrap();
        }
        let requests = hits.join().unwrap();
        assert!(requests[0].starts_with("POST /api/v1/components/demo/ensure "));
        assert!(requests[1].starts_with("POST /api/v1/components/demo/ensure "));
        // The stub keeps only the request head: the body is told by its length, `{}`
        // and `{"lease":"l1","release":true}`.
        for (request, length) in requests.iter().zip([2, 29]) {
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains(&format!("content-length: {length}\r\n")),
                "{request}"
            );
        }
        for bad in [
            vec!["Demo"],
            vec!["demo", "--release"],
            vec!["demo", "--lease", "Not A Lease"],
        ] {
            let args = ["agent24", "components", "ensure"]
                .into_iter()
                .chain(bad.clone());
            assert!(Cli::try_parse_from(args).is_err(), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn components_discover_cli_posts_to_the_discover_route() {
        let (base, hits) = stub_sequence(vec![(
            "202 Accepted",
            r#"{"id":"mcp-files","state":"starting","started":true}"#,
        )]);
        let ep = Endpoint {
            base,
            token: String::new(),
            child: None,
            session: None,
        };
        let cli = Cli::try_parse_from(["agent24", "components", "discover", "mcp-files"]).unwrap();
        let Command::Components {
            action: ComponentsAction::Discover { id, json },
        } = cli.command
        else {
            panic!()
        };
        component_content::discover(&ep, &id, json).await.unwrap();
        let requests = hits.join().unwrap();
        assert!(requests[0].starts_with("POST /api/v1/components/mcp-files/discover "));
        assert!(Cli::try_parse_from(["agent24", "components", "discover", "Mcp_Files"]).is_err());
    }

    /// R-43 review 1: in service mode the daemon answers `presence_required`; the
    /// component commands must ask for approval and retry with the grant.
    #[tokio::test]
    async fn component_lifecycle_elevates_on_presence_required() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let Command::Components { action } =
            Cli::try_parse_from(["agent24", "components", "start", "demo"])
                .unwrap()
                .command
        else {
            panic!()
        };
        let (method, path, json) = component_request(&action).unwrap();
        assert_eq!(path, "/api/v1/components/demo/start");
        assert!(!json);
        let (base, hits) = stub_sequence(vec![
            (
                "403 Forbidden",
                r#"{"error":{"code":"presence_required","message":"confirm in the app"}}"#,
            ),
            (
                "200 OK",
                r#"{"id":"demo","version":"v1.2.3","state":"ready","port":4321}"#,
            ),
        ]);
        let (client, server) = tokio::net::UnixStream::pair().unwrap();
        let daemon = tokio::spawn(async move {
            let (read, mut write) = server.into_split();
            let mut request = String::new();
            BufReader::new(read).read_line(&mut request).await.unwrap();
            for frame in [
                json!({"v":1,"op":"elevation_pending","challenge_id":"c1"}),
                json!({"v":1,"op":"elevated","challenge_id":"c1","grant":"test-grant"}),
            ] {
                write
                    .write_all(format!("{frame}\n").as_bytes())
                    .await
                    .unwrap();
            }
            serde_json::from_str::<Value>(&request).unwrap()
        });
        let ep = Endpoint {
            base,
            token: String::new(),
            child: None,
            session: Some(Box::new(enroll::Session::for_test(client))),
        };
        let body = execute_component(&ep, method, &path).await.unwrap();
        assert_eq!(body["state"], "ready");
        let elevate = daemon.await.unwrap();
        assert_eq!(elevate["op"], "elevate");
        assert_eq!(elevate["method"], "POST");
        assert_eq!(elevate["path"], "/api/v1/components/demo/start");
        let requests = hits.join().unwrap();
        assert!(
            !requests[0]
                .to_ascii_lowercase()
                .contains("x-agent24-elevation")
        );
        assert!(
            requests[1]
                .to_ascii_lowercase()
                .contains("x-agent24-elevation: test-grant")
        );
    }

    /// R-43 review 2: no resident daemon means an error, never a private daemon whose
    /// exit would orphan the component it started.
    #[test]
    fn component_lifecycle_needs_a_resident_daemon() {
        let error = resident_daemon(None).err().unwrap();
        assert!(error.contains("daemon not running"), "{error}");
        for (action, route) in [
            ("start", "/api/v1/components/ark/start"),
            ("stop", "/api/v1/components/ark/stop"),
        ] {
            let Command::Components { action } =
                Cli::try_parse_from(["agent24", "components", action, "ark", "--json"])
                    .unwrap()
                    .command
            else {
                panic!()
            };
            let (method, path, json) = component_request(&action).unwrap();
            assert_eq!(
                (method, path.as_str(), json),
                (reqwest::Method::POST, route, true)
            );
        }
        // `install` is not a one-shot call: it is followed (see the test below).
        for args in [&["list"][..], &["install", "ark"]] {
            let argv = ["agent24", "components"].iter().chain(args);
            let Command::Components { action } = Cli::try_parse_from(argv).unwrap().command else {
                panic!()
            };
            assert!(component_request(&action).is_none());
        }
    }

    /// `components install` asks once and then follows the component's row in the list
    /// until it is no longer `installing`; the progress line reads the row's progress.
    #[tokio::test]
    async fn component_install_follows_the_row_until_it_ends() {
        let (base, hits) = stub_sequence(vec![
            (
                "202 Accepted",
                r#"{"id":"demo","version":"v1.2.3","state":"installing","progress":{"phase":"downloading","total_bytes":2097152}}"#,
            ),
            (
                "200 OK",
                r#"{"components":[{"id":"demo","state":"installing","progress":{"phase":"downloading","received_bytes":1048576,"total_bytes":2097152}}]}"#,
            ),
            (
                "200 OK",
                r#"{"components":[{"id":"demo","state":"installing","progress":{"phase":"verifying"}}]}"#,
            ),
            (
                "200 OK",
                r#"{"components":[{"id":"other","state":"absent"},{"id":"demo","version":"v1.2.3","state":"installed"}]}"#,
            ),
        ]);
        let ep = Endpoint {
            base,
            token: String::new(),
            child: None,
            session: None,
        };
        let row = follow_install(&ep, "demo").await.unwrap();
        assert_eq!(
            (row["id"].as_str(), row["state"].as_str()),
            (Some("demo"), Some("installed"))
        );
        let requests = hits.join().unwrap();
        assert!(
            requests[0].starts_with("POST /api/v1/components/demo/install "),
            "{}",
            requests[0]
        );
        for request in &requests[1..] {
            assert!(request.starts_with("GET /api/v1/components "), "{request}");
        }
        let line = |row: &str| install_progress_line(&serde_json::from_str(row).unwrap());
        assert_eq!(
            line(
                r#"{"progress":{"phase":"downloading","received_bytes":1048576,"total_bytes":2097152}}"#
            ),
            "downloading 1.0/2.0 MB"
        );
        assert_eq!(line(r#"{"progress":{"phase":"unpacking"}}"#), "unpacking");
        assert_eq!(line(r#"{"state":"installing"}"#), "installing");
    }

    /// The same progress for the stall time: stop waiting, and say how to look again.
    /// A row whose progress moves is followed on.
    #[tokio::test]
    async fn component_install_stops_waiting_when_the_progress_stalls() {
        let same = r#"{"components":[{"id":"demo","state":"installing","progress":{"phase":"downloading","received_bytes":1,"total_bytes":9}}]}"#;
        let mut responses = vec![(
            "202 Accepted",
            r#"{"id":"demo","state":"installing","progress":{"phase":"downloading"}}"#,
        )];
        responses.extend(std::iter::repeat_n(("200 OK", same), 12));
        let (base, _hits) = stub_sequence(responses);
        let ep = Endpoint {
            base,
            token: String::new(),
            child: None,
            session: None,
        };
        let started = std::time::Instant::now();
        let err = follow_install_every(
            &ep,
            "demo",
            Duration::from_millis(20),
            Duration::from_millis(100),
        )
        .await
        .unwrap_err();
        assert!(err.contains("may still be installing demo"), "{err}");
        assert!(err.contains("agent24 components list"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
