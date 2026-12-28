use std::{path::Path, process::Command, sync::OnceLock};

// HTTPServer calls socket.getfqdn before listening, which can stall readiness on macOS.
const HTTP_SERVER: &str = r#"import http.server, socketserver, sys

class Server(socketserver.TCPServer):
    allow_reuse_address = True

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b"ok")

    def log_message(self, *args):
        pass

with Server(("127.0.0.1", int(sys.argv[1])), Handler) as server:
    server.serve_forever()
"#;

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

// Resolve Python before the resident launcher filters the parent environment.
// On macOS /usr/bin/python3 can be an Xcode shim, even when it is an absolute path.
pub fn script(template: &str) -> Vec<u8> {
    static PYTHON: OnceLock<String> = OnceLock::new();
    let python = PYTHON.get_or_init(|| {
        let output = Command::new("python3")
            .args([
                "-c",
                "import os, sys; print(os.path.realpath(sys.executable))",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "cannot resolve python3: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let path = stdout.trim_end();
        assert!(
            Path::new(path).is_absolute(),
            "invalid python3 path: {path:?}"
        );
        shell_quote(path)
    });
    template
        .replace(
            "@HTTP_SERVER@",
            &format!("@PYTHON@ -c {}", shell_quote(HTTP_SERVER)),
        )
        .replace("@PYTHON@", python)
        .into_bytes()
}
