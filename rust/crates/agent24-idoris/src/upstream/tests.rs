#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;

#[test]
fn endpoint_input_rejects_non_loopback_and_url_components() {
    for input in [
        "",
        "8088",
        "ftp://127.0.0.1:8088",
        "http://localhost:8088",
        "http://example.com",
        "http://0.0.0.0:8088",
        "http://192.168.1.1:8088",
        "http://[::]:8088",
        "http://[::ffff:127.0.0.1]:8088",
        "http://127.0.0.1:0",
        "http://u:p@127.0.0.1:8088",
        "http://@127.0.0.1:8088",
        "http://127.0.0.1:8088/v1",
        "http://127.0.0.1:8088/..",
        "http://127.0.0.1:8088/%2e",
        "http://127.0.0.1:8088?",
        "http://127.0.0.1:8088/#",
        " http://127.0.0.1:8088",
        "http://127.0.0.1:8088\n",
        "http://127.0.0.1:8088\\v1",
        "http://127.0.0.1:65536",
        "http://127.0.0.1:bad",
    ] {
        assert!(Endpoint::parse(input).is_err(), "accepted {input:?}");
    }
}

#[test]
fn ipv6_loopback_and_http_https_origins_are_allowed() {
    for input in [
        "http://[::1]:8088",
        "https://127.0.0.1:8000/",
        "http://127.0.0.2:8001",
    ] {
        assert!(Endpoint::parse(input).is_ok());
    }
}
