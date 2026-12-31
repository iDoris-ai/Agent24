#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The model gateway on the wire, through the development switch
//! (`AGENT24_DEV_IDORIS_URL` / `_KEY`), which finds the provider the same way
//! the component registry does: roles first, then the call.
use agent24_models::{
    CompletionRequest, Msg, ResponseFormat, ToolSpec,
    router::{Complexity, ModelRouter, Privacy, TaskProfile},
};
use std::{
    process::Command,
    sync::{Arc, Mutex},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

async fn endpoint(content: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
    endpoint_with_redirect(content, None).await
}

async fn endpoint_with_redirect(
    content: &'static str,
    redirect: Option<String>,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let captured = requests.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let captured = captured.clone();
            let redirect = redirect.clone();
            tokio::spawn(async move {
                let mut bytes = Vec::new();
                let mut chunk = [0_u8; 4096];
                loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    bytes.extend_from_slice(&chunk[..n]);
                    if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&bytes[..end]);
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                line.split_once(':')
                                    .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                                    .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if bytes.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                let request = String::from_utf8(bytes).unwrap();
                // The provider's roles: every case answers them, so each case
                // is about the call alone.
                let roles = request.starts_with("GET /admin/api/v1/roles ");
                // Only role aliases are served: a concrete (role-less) model
                // name is refused.
                let role_forbidden = request.starts_with("POST ")
                    && request
                        .split_once("\r\n\r\n")
                        .and_then(|(_, b)| serde_json::from_str::<serde_json::Value>(b).ok())
                        .is_some_and(|b| {
                            !b["model"].as_str().is_some_and(|m| m.starts_with("gw/"))
                        });
                let confirmed = request
                    .to_ascii_lowercase()
                    .contains("x-idoris-headroom-breach: confirmed");
                let headroom = content.starts_with("headroom")
                    && !(content == "headroom-confirmable" && confirmed);
                let attempt = {
                    let mut requests = captured.lock().unwrap();
                    requests.push(request);
                    requests.iter().filter(|r| r.starts_with("POST ")).count()
                };
                if roles {
                    let body = serde_json::json!([
                        {"role":"daily","aliases":["gw/daily"],"bound_model":"daily-model"},
                        {"role":"deep","aliases":["gw/deep"],"bound_model":"deep-model"},
                    ])
                    .to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    socket.write_all(response.as_bytes()).await.unwrap();
                    return;
                }
                let mut body = serde_json::json!({"model":"fixture-model","choices":[{"message":{"role":"assistant","content":content}}],"usage":{"prompt_tokens":1,"completion_tokens":4,"total_tokens":5}});
                if content == "missing-model" {
                    body.as_object_mut().unwrap().remove("model");
                }
                let busy =
                    content.starts_with("busy-") && (content != "busy-success" || attempt <= 2);
                let lifecycle_refusal = headroom
                    || content.starts_with("allocation-")
                    || content == "wrong-busy-type"
                    || busy;
                if lifecycle_refusal {
                    let reason = if busy {
                        "supervisor_busy"
                    } else {
                        "headroom_confirmation_required"
                    };
                    let error_type = if content.starts_with("headroom") {
                        "headroom_confirmation_required"
                    } else if content == "wrong-busy-type" {
                        "other"
                    } else {
                        "local_only_unavailable"
                    };
                    let reason = match content {
                        "allocation-exceeded" => "future_allocation_reason",
                        "allocation-reason-only" => "headroom_confirmation_required",
                        "wrong-busy-type" => "supervisor_busy",
                        _ => reason,
                    };
                    body = serde_json::json!({"error": {"type":error_type, "reason_code":reason,
                        "rule_id":null, "evidence":null, "remediation":"Ask the user to confirm reserved memory headroom."}});
                    if content == "headroom-type-only" {
                        body["error"].as_object_mut().unwrap().remove("reason_code");
                    }
                }
                if role_forbidden {
                    body = serde_json::json!({"error": {"type":"role_forbidden","reason_code":"VIRTUAL_KEY_ROLE_FORBIDDEN"}});
                }
                let body = body.to_string();
                let record = if content == "missing-record" {
                    ""
                } else {
                    "x-idoris-record-id: 00000000-0000-4000-8000-000000000002\r\n"
                };
                let record = if content == "dup-record-id" {
                    format!("{record}x-idoris-record-id: 00000000-0000-4000-8000-000000000003\r\n")
                } else {
                    record.to_owned()
                };
                let locality = match content {
                    "missing-locality" => "",
                    "remote" => "x-idoris-served-locality: remote\r\n",
                    "lan" => "x-idoris-served-locality: lan\r\n",
                    "dup-locality" => {
                        "x-idoris-served-locality: loopback\r\nx-idoris-served-locality: remote\r\n"
                    }
                    _ => "x-idoris-served-locality: loopback\r\n",
                };
                let cache = if content == "invalid-cache" {
                    "x-idoris-cached: maybe\r\n"
                } else if content == "dup-cached" {
                    "x-idoris-cached: false\r\nx-idoris-cached: false\r\n"
                } else if content == "cached-no-origin" {
                    "x-idoris-cached: true\r\n"
                } else {
                    ""
                };
                let status = if role_forbidden {
                    "403 Forbidden"
                } else if content == "redirect" {
                    "307 Temporary Redirect"
                } else if lifecycle_refusal {
                    "503 Unavailable"
                } else {
                    match content {
                        "unavailable" => "503 Unavailable",
                        "refused" => "402 Payment Required",
                        _ => "200 OK",
                    }
                };
                let location = redirect
                    .as_ref()
                    .map(|url| format!("location: {url}/v1/chat/completions\r\n"))
                    .unwrap_or_default();
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n{record}{locality}{cache}{location}content-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            });
        }
    });
    (url, requests)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configured_gateway_is_the_only_http_target() {
    if std::env::var_os("A24_IDORIS_PROBE_CHILD").is_some() {
        let req = CompletionRequest {
            messages: vec![Msg::user("probe")],
            model: None,
            tools: vec![ToolSpec {
                name: "probe_tool".into(),
                description: "fixture".into(),
                parameters: serde_json::json!({"type":"object"}),
            }],
            response_format: Some(ResponseFormat::JsonSchema {
                name: "probe".into(),
                schema: serde_json::json!({"type":"object"}),
                strict: true,
            }),
            max_tokens: std::num::NonZeroU32::new(512),
            disable_thinking: true,
            headroom_confirmed: std::env::var("A24_IDORIS_CONFIRMED").as_deref() == Ok("true"),
            progress: None,
            temperature: None,
        };
        let cancel = CancellationToken::new();
        let case = std::env::var("A24_IDORIS_CASE").unwrap_or_default();
        if case == "cancelled" {
            cancel.cancel();
        }
        let router = ModelRouter::from_env();
        let result = router
            .complete_served(
                TaskProfile {
                    privacy: Privacy::LocalOnly,
                    complexity: Complexity::Complex,
                },
                &req,
                &cancel,
            )
            .await;
        if case.starts_with("headroom")
            || case.starts_with("busy-")
            || case.starts_with("allocation-")
            || case == "wrong-busy-type"
        {
            match case.as_str() {
                "headroom" | "headroom-type-only" => match result.unwrap_err() {
                    agent24_models::ModelError::GatewayHeadroomConfirmationRequired {
                        role,
                        remediation,
                    } => {
                        assert_eq!(role, "gw/deep");
                        assert_eq!(
                            remediation.as_deref(),
                            Some("Ask the user to confirm reserved memory headroom.")
                        );
                    }
                    other => panic!("{other:?}"),
                },
                // A degraded gateway's failed-card reason reaches the caller.
                "allocation-exceeded" => assert!(
                    matches!(&result, Err(agent24_models::ModelError::Unavailable(m)) if m == "unavailable: future_allocation_reason"),
                    "{result:?}"
                ),
                "allocation-reason-only" | "wrong-busy-type" => assert!(
                    matches!(result, Err(agent24_models::ModelError::Unavailable(_))),
                    "{result:?}"
                ),
                "busy-exhausted" => assert!(matches!(
                    result,
                    Err(agent24_models::ModelError::GatewaySupervisorBusy)
                )),
                "busy-success" => assert!(result.is_ok(), "{result:?}"),
                _ => panic!("unknown case"),
            }
            return;
        }
        if !case.is_empty() && case != "proxy" {
            assert!(result.is_err(), "case={case}");
            if ["unavailable", "disconnected"].contains(&case.as_str()) {
                assert!(matches!(
                    result,
                    Err(agent24_models::ModelError::Unavailable(_))
                ));
            }
            if case == "refused" {
                assert!(matches!(
                    result,
                    Err(agent24_models::ModelError::Rejected { status: 402, .. })
                ));
            }
            if case == "cancelled" {
                assert!(matches!(result, Err(agent24_models::ModelError::Cancelled)));
            }
            return;
        }
        let served = result.unwrap();
        assert_eq!(served.provider, "dev-local");
        let evidence = served.gateway.as_ref().unwrap();
        assert_eq!(evidence.record_id, "00000000-0000-4000-8000-000000000002");
        assert_eq!(evidence.served_locality, "loopback");
        assert!(!evidence.cached);
        assert_eq!(evidence.origin_record_id, None);
        assert_eq!(served.response.model_id.as_deref(), Some("fixture-model"));
        assert_eq!(
            served.response.message.content.as_deref(),
            Some(if case == "proxy" { "proxy" } else { "gateway" })
        );
        return;
    }
    let (gateway, received) = endpoint("gateway").await;
    let (direct, bypassed) = endpoint("bypass").await;
    let result = tokio::task::spawn_blocking(move || {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "configured_gateway_is_the_only_http_target",
                "--nocapture",
            ])
            .env("A24_IDORIS_PROBE_CHILD", "1")
            .env_remove("A24_IDORIS_CASE")
            .env("AGENT24_DEV_IDORIS_URL", gateway.clone())
            .env("AGENT24_DEV_IDORIS_KEY", "dev-fixture-secret")
            .env("OMLX_URL", &direct)
            .env("OLLAMA_URL", &direct)
            .env_remove("DEFAULT_MODEL")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let requests = received.lock().unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.starts_with("POST /v1/chat/completions "))
            .count(),
        1
    );
    let post = requests
        .iter()
        .find(|r| r.starts_with("POST /v1/chat/completions "));
    assert!(
        post.is_some(),
        "gateway POSTs=0; direct requests={}; child stdout={}; stderr={}",
        bypassed.lock().unwrap().len(),
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    assert!(bypassed.lock().unwrap().is_empty());
    let post = post.unwrap();
    let (head, body) = post.split_once("\r\n\r\n").unwrap();
    let lower = head.to_ascii_lowercase();
    assert!(lower.contains("x-idoris-privacy: local_only"));
    assert!(lower.contains("x-idoris-complexity: complex"));
    assert!(lower.contains("x-idoris-request-id:"));
    assert!(lower.contains("authorization: bearer dev-fixture-secret"));
    // The roles were read once, with the same authorization, before the call.
    let roles: Vec<_> = requests
        .iter()
        .filter(|r| r.starts_with("GET /admin/api/v1/roles "))
        .collect();
    assert_eq!(roles.len(), 1);
    assert!(
        roles[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer dev-fixture-secret")
    );
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["model"], "gw/deep");
    assert_eq!(body["max_tokens"], 512);
    assert_eq!(body["tools"][0]["function"]["name"], "probe_tool");
    assert_eq!(body["response_format"]["type"], "json_schema");
    assert_eq!(body["chat_template_kwargs"]["enable_thinking"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_evidence_and_credentials_never_fall_back() {
    for case in [
        "non-loopback",
        "userinfo",
        "path",
        "redirect",
        "missing-model",
        "invalid-cache",
        "proxy",
        "missing-locality",
        "remote",
        "lan",
        "dup-locality",
        "dup-record-id",
        "dup-cached",
        "missing-record",
        "cached-no-origin",
        "unavailable",
        "refused",
        "disconnected",
        "missing-key",
        "cancelled",
    ] {
        let (trap, trapped) = endpoint("forbidden").await;
        let (mut gateway, received) = endpoint_with_redirect(case, Some(trap.clone())).await;
        match case {
            "non-loopback" => gateway = gateway.replace("127.0.0.1", "0.0.0.0"),
            "userinfo" => gateway = gateway.replace("http://", "http://fixture:credential@"),
            "path" => gateway.push_str("/unexpected"),
            _ => {}
        }
        if case == "disconnected" {
            let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            gateway = format!("http://{}", socket.local_addr().unwrap());
            drop(socket);
        }
        let (direct, bypassed) = endpoint("bypass").await;
        let result = tokio::task::spawn_blocking(move || {
            let mut cmd = Command::new(std::env::current_exe().unwrap());
            for name in [
                "HTTP_PROXY",
                "http_proxy",
                "HTTPS_PROXY",
                "https_proxy",
                "ALL_PROXY",
                "all_proxy",
                "NO_PROXY",
                "no_proxy",
            ] {
                cmd.env_remove(name);
            }
            if case == "proxy" {
                cmd.env("HTTP_PROXY", &trap).env("ALL_PROXY", &trap);
            }
            cmd.args([
                "--exact",
                "configured_gateway_is_the_only_http_target",
                "--nocapture",
            ])
            .env("A24_IDORIS_PROBE_CHILD", "1")
            .env("A24_IDORIS_CASE", case)
            .env("AGENT24_DEV_IDORIS_URL", gateway.clone())
            .env("AGENT24_DEV_IDORIS_KEY", "dev-fixture-secret")
            .env("OMLX_URL", &direct)
            .env("OLLAMA_URL", &direct)
            .env_remove("DEFAULT_MODEL");
            if case == "missing-key" {
                cmd.env_remove("AGENT24_DEV_IDORIS_KEY");
            }
            cmd.output().unwrap()
        })
        .await
        .unwrap();
        assert!(
            result.status.success(),
            "{case}: {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(bypassed.lock().unwrap().is_empty(), "{case}");
        assert!(
            trapped.lock().unwrap().is_empty(),
            "forbidden endpoint reached: {case}"
        );
        let requests = received.lock().unwrap();
        if [
            "missing-key",
            "cancelled",
            "disconnected",
            "non-loopback",
            "userinfo",
            "path",
        ]
        .contains(&case)
        {
            assert!(requests.is_empty(), "{case}");
        } else {
            assert_eq!(
                requests.iter().filter(|r| r.starts_with("POST ")).count(),
                1,
                "{case}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn headroom_gateway_contract() {
    for (case, confirmed, expected_calls) in [
        ("headroom", false, 1),
        ("headroom", true, 1),
        ("headroom-type-only", false, 1),
        ("allocation-exceeded", false, 1),
        ("allocation-exceeded", true, 1),
        ("allocation-reason-only", false, 1),
        ("wrong-busy-type", false, 1),
        ("", true, 1),
        ("busy-success", false, 3),
        ("busy-success", true, 3),
        ("busy-exhausted", true, 4),
    ] {
        let (gateway, received) = endpoint(if case.is_empty() { "gateway" } else { case }).await;
        let (direct, bypassed) = endpoint("bypass").await;
        let output = tokio::task::spawn_blocking(move || {
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "configured_gateway_is_the_only_http_target",
                    "--nocapture",
                ])
                .env("A24_IDORIS_PROBE_CHILD", "1")
                .env("A24_IDORIS_CASE", case)
                .env("A24_IDORIS_CONFIRMED", confirmed.to_string())
                .env("AGENT24_DEV_IDORIS_URL", gateway.clone())
                .env("AGENT24_DEV_IDORIS_KEY", "headroom-fixture-secret")
                .env("OMLX_URL", &direct)
                .env("OLLAMA_URL", &direct)
                .env_remove("DEFAULT_MODEL")
                .output()
                .unwrap()
        })
        .await
        .unwrap();
        assert!(
            output.status.success(),
            "case={case}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        let requests = received.lock().unwrap();
        let posts: Vec<_> = requests.iter().filter(|r| r.starts_with("POST ")).collect();
        assert_eq!(posts.len(), expected_calls, "{case}");
        assert!(bypassed.lock().unwrap().is_empty(), "{case}");
        for post in &posts {
            assert!(post.starts_with("POST /v1/chat/completions "), "{post}");
            assert_eq!(
                post.to_ascii_lowercase()
                    .contains("x-idoris-headroom-breach: confirmed\r\n"),
                confirmed,
                "{case}"
            );
        }
        let request_ids: Vec<_> = posts
            .iter()
            .map(|post| {
                post.lines()
                    .find(|line| line.starts_with("x-idoris-request-id:"))
                    .unwrap()
            })
            .collect();
        assert!(request_ids.iter().all(|id| id == &request_ids[0]));
    }
}
