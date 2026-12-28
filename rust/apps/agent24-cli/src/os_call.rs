//! Explicit CLI operations for the two domain modules. Documents sends through
//! its shared client. The route test below checks its requests against this table.
use std::path::{Path, PathBuf};

use agent24_documents_client::{Response, http::HttpTransport, import_file, route};
use reqwest::{Method, header::HeaderValue};
use serde_json::Value;

use crate::{Endpoint, bearer, client, documents, qs_encode};

#[rustfmt::skip]
pub(crate) const OS_CALL_OPS: &[(&str, &str, Method, &str)] = &[
    ("sin90", "listDirections", Method::GET, "/api/v1/sin90/directions"),
    ("sin90", "createDirection", Method::POST, "/api/v1/sin90/directions"),
    ("sin90", "listBlocks", Method::GET, "/api/v1/sin90/schedule-blocks"),
    ("sin90", "createBlock", Method::POST, "/api/v1/sin90/schedule-blocks"),
    ("sin90", "transitionBlock", Method::PATCH, "/api/v1/sin90/schedule-blocks/{id}"),
    ("sin90", "listProposals", Method::GET, "/api/v1/sin90/proposals"),
    ("sin90", "submitProposal", Method::POST, "/api/v1/sin90/proposals"),
    ("sin90", "getProposal", Method::GET, "/api/v1/sin90/proposals/{id}"),
    ("sin90", "acceptProposal", Method::POST, "/api/v1/sin90/proposals/{id}/accept"),
    ("sin90", "attention", Method::GET, "/api/v1/sin90/attention"),
    ("documents", "capabilities", Method::GET, "/api/v1/documents/capabilities"),
    ("documents", "list", Method::GET, "/api/v1/documents/documents"),
    ("documents", "get", Method::GET, "/api/v1/documents/documents/{document_id}"),
    ("documents", "import", Method::POST, "/api/v1/documents/uploads"),
    ("documents", "import", Method::POST, "/api/v1/documents/uploads/{upload_id}/chunks"),
    ("documents", "import", Method::POST, "/api/v1/documents/imports"),
    ("documents", "job", Method::GET, "/api/v1/documents/jobs/{job_id}"),
    ("documents", "cancelJob", Method::POST, "/api/v1/documents/jobs/{job_id}/cancel"),
    ("documents", "retryJob", Method::POST, "/api/v1/documents/jobs/{job_id}/retry"),
    ("documents", "readText", Method::GET, "/api/v1/documents/documents/{document_id}/revisions/{revision}/text"),
    ("documents", "find", Method::POST, "/api/v1/documents/documents/{document_id}/find"),
    ("documents", "extract", Method::POST, "/api/v1/documents/documents/{document_id}/extractions"),
    ("documents", "getExtraction", Method::GET, "/api/v1/documents/extractions/{extraction_id}"),
];

fn actor_key(root: &Path) -> Option<HeaderValue> {
    use std::os::unix::fs::MetadataExt;
    use zeroize::Zeroizing;

    #[derive(serde::Deserialize)]
    struct Keys {
        human: String,
    }

    let file = std::fs::File::open(root.join("os/sin90/actor-keys.json")).ok()?;
    let meta = file.metadata().ok()?;
    if meta.mode() & 0o777 != 0o600 || meta.uid() != rustix::process::getuid().as_raw() {
        return None;
    }
    let keys: Keys = serde_json::from_reader(file).ok()?;
    let human = Zeroizing::new(keys.human);
    if human.len() < 32 || !human.bytes().all(|c| c.is_ascii_graphic()) {
        return None;
    }
    let mut header = HeaderValue::from_bytes(human.as_bytes()).ok()?;
    header.set_sensitive(true);
    Some(header)
}

enum Call {
    Documents(Value),
    Import(PathBuf),
    Sin90 {
        method: Method,
        path: String,
        args: Value,
        key: Option<HeaderValue>,
    },
}

impl Call {
    // Validate before discovery: a rejected command must not even probe /health.
    fn parse(module: &str, op: &str, json: Option<&str>, root: &Path) -> Result<Self, String> {
        if !matches!(module, "sin90" | "documents") {
            return Err("os call supports only sin90 and documents".into());
        }
        let (_, _, method, template) = OS_CALL_OPS
            .iter()
            .find(|(m, o, _, _)| (*m, *o) == (module, op))
            .ok_or_else(|| {
                let mut names: Vec<_> = OS_CALL_OPS
                    .iter()
                    .filter(|row| row.0 == module)
                    .map(|row| row.1)
                    .collect();
                names.dedup();
                format!(
                    "unknown {module} operation; choose from {}",
                    names.join(", ")
                )
            })?;
        let mut args: serde_json::Map<String, Value> =
            serde_json::from_str(json.unwrap_or("{}"))
                .map_err(|_| "--json must be one JSON object")?;
        if module == "documents" {
            if args.contains_key("op") {
                return Err("supply the documents operation only as a positional argument".into());
            }
            if op == "import" {
                let path = args
                    .get("path")
                    .and_then(Value::as_str)
                    .filter(|p| !p.is_empty())
                    .ok_or("documents import requires path")?;
                return Ok(Self::Import(path.into()));
            }
            args.insert("op".into(), op.into());
            let req = Value::Object(args);
            route(&req).ok_or("invalid documents arguments")?;
            return Ok(Self::Documents(req));
        }
        let path = if template.contains("{id}") {
            let Some(Value::String(id)) = args.remove("id") else {
                return Err("a string id is required".into());
            };
            if matches!(id.as_str(), "" | "." | "..") {
                return Err("invalid id".into());
            }
            template.replace("{id}", &qs_encode(&id))
        } else {
            (*template).to_owned()
        };
        let key = if *method == Method::GET {
            None
        } else {
            Some(actor_key(root).ok_or("Sin90 human actor key missing or invalid")?)
        };
        Ok(Self::Sin90 {
            method: method.clone(),
            path,
            args: Value::Object(args),
            key,
        })
    }

    async fn execute(self, ep: &Endpoint) -> Result<Value, String> {
        let transport = || HttpTransport::new(&ep.base, Some(ep.token().to_owned()));
        let res = match self {
            Self::Documents(req) => documents::against_endpoint(ep, &transport()?, &req).await,
            Self::Import(path) => {
                let transport = transport()?;
                let first = import_file(&path, &transport, &mut |_| {}).await;
                if documents::needs_delegation(&first) {
                    documents::delegate(ep, "documents")
                        .await
                        .map_err(document_error)?;
                    import_file(&path, &transport, &mut |_| {}).await
                } else {
                    first
                }
            }
            Self::Sin90 {
                method,
                path,
                args,
                key,
            } => {
                let url = format!("{}{path}", ep.base);
                let send = || async {
                    let req = bearer(ep, client().request(method.clone(), &url))
                        .timeout(std::time::Duration::from_secs(35));
                    let req = match &key {
                        Some(value) => req.header("x-sin90-actor-key", value).json(&args),
                        None => req.query(&args),
                    };
                    let reply = req.send().await?;
                    Ok::<_, reqwest::Error>((reply.status(), reply.json::<Value>().await?))
                };
                let (mut status, mut body) = send().await.map_err(|e| e.to_string())?;
                if key.is_some()
                    && status == 403
                    && body["error"]["code"] == "module_delegation_required"
                {
                    documents::delegate(ep, "sin90")
                        .await
                        .map_err(document_error)?;
                    (status, body) = send().await.map_err(|e| e.to_string())?;
                }
                return if status.is_success() {
                    Ok(body)
                } else {
                    Err(format!(
                        "Sin90 {status}: {}",
                        crate::daemon_error_line(&body)
                    ))
                };
            }
        };
        match res {
            Response::Ok { data, .. } => Ok(data),
            error => Err(document_error(error)),
        }
    }
}

fn document_error(res: Response) -> String {
    match res {
        Response::Err { error, .. } => format!("{}: {}", error.code, error.message),
        Response::Ok { .. } => unreachable!(),
    }
}

pub(crate) async fn run(module: &str, op: &str, json: Option<&str>) -> Result<(), String> {
    let root = agent24_protocol::data_dir::data_dir().map_err(|e| e.to_string())?;
    let call = Call::parse(module, op, json, &root)?;
    let ep = crate::attach_only_with_enrollment(true)
        .await?
        .ok_or("os call requires a running daemon")?;
    let result = call.execute(&ep).await;
    crate::finish(ep).await;
    println!("{}", result?);
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    const HUMAN: &str = "fake-actor-value-for-the-test-only";
    const DOC: &str = "doc_00000000000000000000000001";
    const JOB: &str = "job_00000000000000000000000002";
    const EXT: &str = "ext_00000000000000000000000003";
    const UPLOAD: &str = "upl_00000000000000000000000004";
    const OK: (u16, &str) = (200, "{}");

    fn fixture() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("os/sin90");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("actor-keys.json");
        fs::write(&file, json!({"human":HUMAN}).to_string()).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(root.path().join("example.txt"), "abc").unwrap();
        root
    }

    fn sample(op: &str, root: &Path) -> Value {
        match op {
            "listDirections" | "listBlocks" | "listProposals" | "capabilities" | "list" => {
                json!({})
            }
            "createDirection" => json!({"title":"test","target_window":"2027-Q1"}),
            "createBlock" => json!({"planned_minutes":30}),
            "transitionBlock" => json!({"id":"item","to":"started"}),
            "submitProposal" => json!({"id":"p1","status":"pending","source":"rule","ops":[]}),
            "getProposal" | "acceptProposal" => json!({"id":"item"}),
            "attention" => json!({"start":"2026-01-01T00:00:00Z","end":"2026-01-02T00:00:00Z"}),
            "get" => json!({"documentId":DOC}),
            "readText" => json!({"documentId":DOC,"revision":1}),
            "find" => json!({"documentId":DOC,"revision":1,"query":"abc"}),
            "extract" => json!({"documentId":DOC,"revision":1,"schema":{}}),
            "getExtraction" => json!({"extractionId":EXT}),
            "job" | "cancelJob" | "retryJob" => json!({"jobId":JOB}),
            "import" => json!({"path":root.join("example.txt")}),
            _ => panic!("missing sample for {op}"),
        }
    }

    fn expand(path: &str) -> String {
        path.replace("{id}", "item")
            .replace("{document_id}", DOC)
            .replace("{job_id}", JOB)
            .replace("{revision}", "1")
            .replace("{extraction_id}", EXT)
            .replace("{upload_id}", UPLOAD)
    }

    // Read the whole body, including the raw upload chunk, before replying.
    async fn record(call: Call, replies: &[(u16, &str)]) -> Vec<String> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (client, _peer) = tokio::net::UnixStream::pair().unwrap();
        let ep = Endpoint {
            base: format!("http://{}", listener.local_addr().unwrap()),
            token: String::new(),
            child: None,
            session: Some(Box::new(crate::enroll::Session::for_test(client))),
        };
        let serve = async {
            let mut hits = Vec::new();
            for (status, body) in replies {
                let mut stream = BufReader::new(listener.accept().await.unwrap().0);
                let mut raw = String::new();
                while !raw.ends_with("\r\n\r\n") {
                    assert_ne!(stream.read_line(&mut raw).await.unwrap(), 0);
                }
                let len = raw
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .map_or(0, |s| s.parse().unwrap());
                let mut bytes = vec![0; len];
                stream.read_exact(&mut bytes).await.unwrap();
                raw.push_str(std::str::from_utf8(&bytes).unwrap());
                assert!(raw.contains("authorization: Bearer test-token"));
                hits.push(raw);
                let reply = format!(
                    "HTTP/1.1 {status} Stub\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
            }
            hits
        };
        let (result, hits) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(call.execute(&ep), serve)
        })
        .await
        .unwrap();
        result.unwrap();
        hits
    }

    #[tokio::test]
    async fn os_call_every_row_reaches_its_route() {
        use crate::{Cli, Command, OsAction};
        use clap::Parser;

        let root = fixture();
        let upload = json!({"upload_id":UPLOAD,"total_size":3,"received":0,
            "sha256":"sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"})
        .to_string();
        let mut seen = std::collections::HashSet::new();
        for &(module, op, _, _) in OS_CALL_OPS {
            if !seen.insert((module, op)) {
                continue;
            }
            let args = sample(op, root.path()).to_string();
            let cli = Cli::try_parse_from(["agent24", "os", "call", module, op, "--json", &args])
                .unwrap();
            let Command::Os {
                action:
                    OsAction::Call {
                        module: name,
                        op: operation,
                        json,
                    },
            } = cli.command
            else {
                panic!("expected os call");
            };
            let call = Call::parse(&name, &operation, json.as_deref(), root.path()).unwrap();
            let hits = if op == "import" {
                record(call, &[(201, &upload), (200, r#"{"received":3}"#), OK]).await
            } else {
                record(call, &[OK]).await
            };
            let expected: Vec<_> = OS_CALL_OPS
                .iter()
                .filter(|(m, o, _, _)| (*m, *o) == (module, op))
                .map(|(_, _, method, path)| format!("{method} {} HTTP/1.1", expand(path)))
                .collect();
            let actual: Vec<_> = hits
                .iter()
                .map(|raw| {
                    let line = raw.lines().next().unwrap();
                    if op == "attention" {
                        assert!(line.contains("start=2026-01-01T00%3A00%3A00Z"));
                        assert!(line.contains("end=2026-01-02T00%3A00%3A00Z"));
                        format!("{} HTTP/1.1", line.split_once('?').unwrap().0)
                    } else {
                        line.to_owned()
                    }
                })
                .collect();
            assert_eq!(actual, expected, "{module} {op}");
        }
    }

    #[test]
    fn os_call_unknown_module_or_op_is_refused_unsent() {
        let root = fixture();
        for (module, op, args) in [
            ("email", "list", "{}"),
            ("sin90", "list", "{}"),
            ("documents", "delete", "{}"),
            ("documents", "list", r#"{"op":"delete"}"#),
            ("sin90", "listBlocks", "[]"),
            ("sin90", "transitionBlock", r#"{"id":".."}"#),
        ] {
            assert!(Call::parse(module, op, Some(args), root.path()).is_err());
        }
    }

    #[tokio::test]
    async fn os_call_sin90_write_sends_actor_key_and_read_does_not() {
        let root = fixture();
        let args = r#"{"id":"x/y","to":"started"}"#;
        let write = Call::parse("sin90", "transitionBlock", Some(args), root.path()).unwrap();
        let hits = record(write, &[OK]).await;
        assert!(hits[0].starts_with("PATCH /api/v1/sin90/schedule-blocks/x%2Fy HTTP/1.1"));
        assert!(hits[0].contains(&format!("x-sin90-actor-key: {HUMAN}\r\n")));
        assert!(hits[0].ends_with(r#"{"to":"started"}"#));
        let read = Call::parse("sin90", "listDirections", None, root.path()).unwrap();
        assert!(!record(read, &[OK]).await[0].contains("x-sin90-actor-key"));
    }

    #[test]
    fn os_call_sin90_write_without_key_is_refused_unsent() {
        let root = tempfile::tempdir().unwrap();
        let parse = || Call::parse("sin90", "createDirection", None, root.path());
        assert!(parse().is_err());
        assert!(Call::parse("sin90", "listDirections", None, root.path()).is_ok());
        let file = root.path().join("os/sin90/actor-keys.json");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, json!({"human":HUMAN}).to_string()).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(parse().is_err());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        for bad in ["short", "invalid value with spaces even if long"] {
            fs::write(&file, json!({"human":bad}).to_string()).unwrap();
            assert!(parse().is_err());
        }
    }

    #[tokio::test]
    async fn os_call_write_requests_delegation_once_then_retries() {
        let root = fixture();
        let denied = (
            403,
            r#"{"error":{"code":"module_delegation_required","message":"confirm"}}"#,
        );
        for (module, op) in [("sin90", "createDirection"), ("documents", "cancelJob")] {
            let args = sample(op, root.path()).to_string();
            let call = Call::parse(module, op, Some(&args), root.path()).unwrap();
            let hits = record(call, &[denied, OK, OK]).await;
            assert!(hits[1].starts_with(&format!("POST /api/v1/os/{module}/delegation HTTP/1.1")));
            assert!(!hits[1].contains("x-sin90-actor-key"));
            assert_eq!(hits[0], hits[2]);
        }
    }

    #[test]
    fn os_call_documents_rows_match_documents_client_route() {
        use agent24_documents_client::{Method as Verb, route};
        let root = fixture();
        for (module, op, method, path) in OS_CALL_OPS {
            // import_file sends three requests and has no single route().
            if *module != "documents" || *op == "import" {
                continue;
            }
            let mut req = sample(op, root.path());
            req["op"] = json!(op);
            let actual = route(&req).unwrap();
            assert_eq!(actual.path, expand(path));
            assert_eq!(
                *method,
                match actual.method {
                    Verb::Get => Method::GET,
                    Verb::Post => Method::POST,
                }
            );
        }
    }
}
