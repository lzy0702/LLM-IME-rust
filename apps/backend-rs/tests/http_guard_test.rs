use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::State;
use axum::middleware;
use axum::routing::get;
use axum::{Json, Router};
use llm_ime_backend::http::bind::bind_exclusive_loopback_range;
use llm_ime_backend::http::guard::{
    is_allowed_host, is_ipv4_literal, is_local_origin, is_loopback_address, loopback_bind_host,
    pre_routing_guard_middleware, GuardConfig,
};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct RawHttpResponse {
    status: u16,
    headers: HashMap<String, String>,
    body: String,
}

impl RawHttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

async fn send_raw_request(
    port: u16,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: &str,
) -> RawHttpResponse {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect loopback test server");

    let has_host = extra_headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("host"));

    let mut req = format!("{method} {path} HTTP/1.1\r\n");
    if !has_host {
        req.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    }
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("Connection: close\r\n\r\n");
    req.push_str(body);

    stream.write_all(req.as_bytes()).await.expect("write request");

    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    let text = String::from_utf8(buf).expect("valid utf-8 HTTP response");

    let (head, resp_body) = text
        .split_once("\r\n\r\n")
        .expect("HTTP response header/body separator");
    let mut lines = head.split("\r\n");
    let status_line = lines.next().expect("HTTP status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("numeric status code");

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }

    RawHttpResponse {
        status,
        headers,
        body: resp_body.to_owned(),
    }
}

fn check_pure_helpers() {
    // is_ipv4_literal
    assert!(is_ipv4_literal("127.0.0.1"));
    assert!(is_ipv4_literal("0.0.0.0"));
    assert!(is_ipv4_literal("255.255.255.255"));
    assert!(!is_ipv4_literal(""));
    assert!(!is_ipv4_literal("127.0.0.256"));
    assert!(!is_ipv4_literal("127.0.0.999"));
    assert!(!is_ipv4_literal("127.evil.example"));
    assert!(!is_ipv4_literal("127.1.2.3.4"));
    assert!(!is_ipv4_literal("127.0.0"));

    // is_loopback_address
    assert!(is_loopback_address("127.0.0.1"));
    assert!(is_loopback_address("127.31.5.7"));
    assert!(is_loopback_address("::1"));
    assert!(is_loopback_address("::ffff:127.0.0.1"));
    assert!(!is_loopback_address("192.168.1.10"));
    assert!(!is_loopback_address("10.0.0.1"));
    assert!(!is_loopback_address("127.evil.example"));
    assert!(!is_loopback_address("127.0.0.1.evil.example"));
    assert!(!is_loopback_address("127.0.0.999"));
    assert!(!is_loopback_address("127.0.0.256"));
    assert!(!is_loopback_address("::ffff:192.168.1.10"));
    assert!(!is_loopback_address(""));

    // is_local_origin
    assert!(is_local_origin("http://127.0.0.1:45991"));
    assert!(is_local_origin("http://localhost:8080"));
    assert!(!is_local_origin("https://evil.example"));
    assert!(!is_local_origin("https://127.0.0.1:45991"));
    assert!(!is_local_origin("http://127.0.0.1.evil.example:80"));
    assert!(!is_local_origin("http://localhost.evil.example:80"));
    assert!(!is_local_origin("HTTP://127.0.0.1:80"));
    assert!(!is_local_origin("http://127.0.0.1"));
    assert!(!is_local_origin("http://[::1]:45991"));
    assert!(!is_local_origin("null"));
    assert!(!is_local_origin(""));

    // loopback_bind_host
    assert_eq!(loopback_bind_host("127.0.0.1"), "127.0.0.1");
    assert_eq!(loopback_bind_host("127.31.5.7"), "127.31.5.7");
    assert_eq!(loopback_bind_host("localhost"), "localhost");
    assert_eq!(loopback_bind_host("::1"), "127.0.0.1");
    assert_eq!(loopback_bind_host("0.0.0.0"), "127.0.0.1");
    assert_eq!(loopback_bind_host("::"), "127.0.0.1");
    assert_eq!(loopback_bind_host("192.168.1.5"), "127.0.0.1");
    assert_eq!(loopback_bind_host("127.evil.com"), "127.0.0.1");
    assert_eq!(loopback_bind_host(""), "127.0.0.1");

    // is_allowed_host
    assert!(is_allowed_host("127.0.0.1:46111", 46111));
    assert!(is_allowed_host("127.31.5.7:46111", 46111));
    assert!(is_allowed_host("localhost:46111", 46111));
    assert!(is_allowed_host("LOCALHOST:46111", 46111));
    assert!(is_allowed_host("127.0.0.1", 80));
    assert!(!is_allowed_host("127.0.0.1", 46111));
    assert!(!is_allowed_host("127.0.0.1:80", 46111));
    assert!(!is_allowed_host("127.0.0.1:46112", 46111));
    assert!(!is_allowed_host("evil.com:46111", 46111));
    assert!(!is_allowed_host("127.0.0.1.evil.example:46111", 46111));
    assert!(!is_allowed_host("192.168.1.10:46111", 46111));
    assert!(!is_allowed_host("[::1]:46111", 46111));
    assert!(!is_allowed_host("localhost:", 80));
    assert!(!is_allowed_host("", 46111));
    assert!(!is_allowed_host("127.0.0.1:46111", 0));
}

async fn ok_handler() -> Json<Value> {
    Json(json!({ "ok": true }))
}

fn build_test_app(config: Arc<GuardConfig>) -> Router {
    Router::new()
        .route("/api/status", get(ok_handler))
        .route("/api/settings", get(ok_handler).post(ok_handler))
        .route("/api/context", get(ok_handler))
        .route("/api/ime/health", get(ok_handler))
        .layer(middleware::from_fn_with_state(
            config,
            |st: State<Arc<GuardConfig>>, req, next| pre_routing_guard_middleware(st, req, next),
        ))
}

#[tokio::test]
async fn http_five_stage_guard_dns_rebinding_cors_and_ime_bearer_auth() {
    check_pure_helpers();

    // Verify occupied-port rollover in bind_exclusive_loopback_range.
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("bind occupied port");
    let occupied_port = occupied.local_addr().expect("occupied local_addr").port();

    let (listener, bind_host, port) =
        bind_exclusive_loopback_range("0.0.0.0", occupied_port).expect("bind exclusive range");
    assert_eq!(bind_host, "127.0.0.1");
    assert!(
        port > occupied_port && port <= occupied_port.saturating_add(100),
        "expected rollover port in ({occupied_port}, {}], got {port}",
        occupied_port.saturating_add(100)
    );
    drop(occupied);

    let config = Arc::new(GuardConfig {
        bound_port: port,
        shared_secret: Some("guard-test-secret".to_owned()),
    });
    let app = build_test_app(config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    // (1) Foreign Origin rejected with 403, Vary: Origin, Connection: close, JSON error body.
    for (method, path) in [("GET", "/api/context"), ("POST", "/api/settings")] {
        let res = send_raw_request(
            port,
            method,
            path,
            &[("Origin", "https://evil.example")],
            if method == "POST" { "{}" } else { "" },
        )
        .await;
        assert_eq!(res.status, 403);
        assert_eq!(res.header("vary"), Some("Origin"));
        assert_eq!(res.header("connection"), Some("close"));
        assert_eq!(
            res.header("content-type"),
            Some("application/json; charset=utf-8")
        );
        let parsed: Value = serde_json::from_str(&res.body).expect("JSON error body");
        assert!(parsed.get("error").and_then(Value::as_str).is_some());
    }

    // (2) No-Origin GET returns 200 with Vary: Origin and NO Access-Control-Allow-Origin.
    let res = send_raw_request(port, "GET", "/api/settings", &[], "").await;
    assert_eq!(res.status, 200);
    assert_eq!(res.header("vary"), Some("Origin"));
    assert_eq!(res.header("access-control-allow-origin"), None);

    // (3) Valid local Origin echoes ACAO and Vary: Origin.
    let local_origin = "http://localhost:5173";
    let res = send_raw_request(port, "GET", "/api/settings", &[("Origin", local_origin)], "").await;
    assert_eq!(res.status, 200);
    assert_eq!(res.header("vary"), Some("Origin"));
    assert_eq!(res.header("access-control-allow-origin"), Some(local_origin));

    // (4) Forged / wrong-port / portless Host rejected with 403, Connection: close.
    for bad_host in [
        format!("evil.com:{port}"),
        format!("127.0.0.1:{}", port.wrapping_add(1)),
        "127.0.0.1".to_owned(),
        format!("[::1]:{port}"),
    ] {
        let res = send_raw_request(port, "GET", "/api/settings", &[("Host", &bad_host)], "").await;
        assert_eq!(res.status, 403, "expected 403 for Host={bad_host}");
        assert_eq!(res.header("vary"), Some("Origin"));
        assert_eq!(res.header("connection"), Some("close"));
        assert_eq!(
            res.header("content-type"),
            Some("application/json; charset=utf-8")
        );
        let parsed: Value = serde_json::from_str(&res.body).expect("JSON error body");
        assert!(parsed.get("error").and_then(Value::as_str).is_some());
    }

    // (5) Valid localhost Host (case-insensitive) succeeds.
    for good_host in [format!("localhost:{port}"), format!("LOCALHOST:{port}")] {
        let res = send_raw_request(port, "GET", "/api/settings", &[("Host", &good_host)], "").await;
        assert_eq!(res.status, 200, "expected 200 for Host={good_host}");
        assert_eq!(res.header("vary"), Some("Origin"));
    }

    // (6) OPTIONS preflight: foreign Origin -> 403; local Origin -> 204 + ACAO/ACAM/ACAH; no Origin -> 204.
    let res = send_raw_request(
        port,
        "OPTIONS",
        "/api/settings",
        &[("Origin", "https://evil.example")],
        "",
    )
    .await;
    assert_eq!(res.status, 403);
    assert_eq!(res.header("vary"), Some("Origin"));
    assert_eq!(res.header("connection"), Some("close"));

    let res = send_raw_request(
        port,
        "OPTIONS",
        "/api/settings",
        &[("Origin", local_origin)],
        "",
    )
    .await;
    assert_eq!(res.status, 204);
    assert_eq!(res.header("vary"), Some("Origin"));
    assert_eq!(res.header("access-control-allow-origin"), Some(local_origin));
    assert_eq!(
        res.header("access-control-allow-methods"),
        Some("GET, POST, OPTIONS")
    );
    assert_eq!(
        res.header("access-control-allow-headers"),
        Some("Content-Type, Authorization")
    );

    let res = send_raw_request(port, "OPTIONS", "/api/settings", &[], "").await;
    assert_eq!(res.status, 204);
    assert_eq!(res.header("vary"), Some("Origin"));
    assert_eq!(res.header("access-control-allow-origin"), None);
    assert_eq!(
        res.header("access-control-allow-methods"),
        Some("GET, POST, OPTIONS")
    );
    assert_eq!(
        res.header("access-control-allow-headers"),
        Some("Content-Type, Authorization")
    );

    // (7) /api/status is NOT gated by shared_secret.
    let res = send_raw_request(port, "GET", "/api/status", &[], "").await;
    assert_eq!(res.status, 200);
    assert_eq!(res.header("vary"), Some("Origin"));
    assert_eq!(res.header("access-control-allow-origin"), None);

    // (8) /api/ime/* requires Authorization: Bearer <secret>.
    for auth in [None, Some("Bearer wrong-secret")] {
        let headers: Vec<(&str, &str)> = match auth {
            Some(v) => vec![("Authorization", v)],
            None => vec![],
        };
        let res = send_raw_request(port, "GET", "/api/ime/health", &headers, "").await;
        assert_eq!(res.status, 401);
        assert_eq!(res.header("vary"), Some("Origin"));
        assert_eq!(res.header("connection"), Some("close"));
        assert_eq!(
            res.header("content-type"),
            Some("application/json; charset=utf-8")
        );
        let parsed: Value = serde_json::from_str(&res.body).expect("JSON error body");
        assert_eq!(parsed["error"], "IME 接口未授权");
    }

    let res = send_raw_request(
        port,
        "GET",
        "/api/ime/health",
        &[("Authorization", "Bearer guard-test-secret")],
        "",
    )
    .await;
    assert_eq!(res.status, 200);
    assert_eq!(res.header("vary"), Some("Origin"));

    server.abort();
}
