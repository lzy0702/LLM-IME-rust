use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    AUTHORIZATION, CONNECTION, CONTENT_TYPE, HOST, ORIGIN, VARY,
};
use axum::http::{HeaderValue, Method, Request, StatusCode};
use axum::middleware::Next;
use axum::response::Response;

/// Runtime configuration for the 5-stage pre-routing HTTP guard.
#[derive(Debug, Clone)]
pub struct GuardConfig {
    pub bound_port: u16,
    pub shared_secret: Option<String>,
}

/// True for a dotted IPv4 literal: exactly four decimal octets 0..=255.
/// Rejects look-alikes such as `"127.evil.example"` or `"127.1.2.3.4"`.
pub fn is_ipv4_literal(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut octets = 0u8;
    let mut i = 0usize;
    while i < bytes.len() {
        let mut value = 0u32;
        let mut digits = 0u8;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            value = value * 10 + u32::from(bytes[i] - b'0');
            digits += 1;
            if value > 255 || digits > 3 {
                return false;
            }
            i += 1;
        }
        if digits == 0 {
            return false;
        }
        octets += 1;
        if octets == 4 {
            return i == bytes.len();
        }
        if i >= bytes.len() || bytes[i] != b'.' {
            return false;
        }
        i += 1;
    }
    false
}

/// True for loopback peer addresses: `127.0.0.0/8`, `::1`, and `::ffff:127.0.0.0/8`.
pub fn is_loopback_address(addr: &str) -> bool {
    if addr == "::1" {
        return true;
    }
    let v4 = addr.strip_prefix("::ffff:").unwrap_or(addr);
    v4.starts_with("127.") && is_ipv4_literal(v4)
}

/// True for a browser `Origin` allowed to call the API.
/// Only lowercase `http://127.0.0.1:` and `http://localhost:` prefixes are accepted.
pub fn is_local_origin(origin: &str) -> bool {
    origin.starts_with("http://127.0.0.1:") || origin.starts_with("http://localhost:")
}

/// True for a `Host` header naming this loopback instance (`localhost` or `127.0.0.0/8`,
/// case-insensitive) with the actually bound port. Rejects missing/mismatched ports,
/// foreign names, and IPv6 literals (`[::1]:<port>`).
pub fn is_allowed_host(host_header: &str, port: u16) -> bool {
    if port == 0 || host_header.is_empty() || host_header.starts_with('[') {
        return false;
    }
    let (name, host_port) = match host_header.rfind(':') {
        Some(colon) => {
            let name = &host_header[..colon];
            let port_text = &host_header[colon + 1..];
            if port_text.is_empty() {
                return false;
            }
            let mut value = 0u32;
            for b in port_text.bytes() {
                if !b.is_ascii_digit() {
                    return false;
                }
                value = value * 10 + u32::from(b - b'0');
                if value > u32::from(u16::MAX) {
                    return false;
                }
            }
            (name, value as u16)
        }
        None => (host_header, 80u16),
    };
    if host_port != port {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    if lower == "localhost" {
        return true;
    }
    lower.starts_with("127.") && is_ipv4_literal(&lower)
}

/// Normalizes a requested bind host to IPv4 loopback (`"127.0.0.1"`), preserving only
/// `"localhost"` and valid `127.a.b.c` literals.
pub fn loopback_bind_host(requested: &str) -> String {
    if requested == "localhost" {
        return requested.to_owned();
    }
    if requested.starts_with("127.") && is_ipv4_literal(requested) {
        return requested.to_owned();
    }
    "127.0.0.1".to_owned()
}

fn reject_json(status: StatusCode, message: &str) -> Response {
    let body = serde_json::json!({ "error": message }).to_string();
    let mut res = Response::new(Body::from(body));
    *res.status_mut() = status;
    let headers = res.headers_mut();
    headers.insert(VARY, HeaderValue::from_static("Origin"));
    headers.insert(CONNECTION, HeaderValue::from_static("close"));
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    res
}

/// 5-stage pre-routing HTTP guard:
/// 1. Loopback peer address check (`403`).
/// 2. `Host` header DNS-rebinding check against `config.bound_port` (`403`).
/// 3. `Origin` header CORS check: absent -> no ACAO; valid -> echo ACAO; invalid -> `403`.
/// 4. `OPTIONS` preflight -> `204` with allowed methods and headers.
/// 5. `/api/ime/*` optional `Authorization: Bearer <secret>` gate (`401`).
pub async fn pre_routing_guard_middleware(
    State(config): State<Arc<GuardConfig>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    // Stage 1: Connection layer - loopback peers only.
    let peer_addr = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip().to_string());
    match peer_addr.as_deref() {
        Some(addr) if is_loopback_address(addr) => {}
        _ => return reject_json(StatusCode::FORBIDDEN, "forbidden: loopback clients only"),
    }

    // Stage 2: Host header DNS-rebinding guard.
    let host = req
        .headers()
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !is_allowed_host(host, config.bound_port) {
        return reject_json(StatusCode::FORBIDDEN, "forbidden: unexpected Host header");
    }

    // Stage 3: Browser cross-site Origin guard.
    let echo_origin = match req.headers().get(ORIGIN) {
        None => None,
        Some(raw) => {
            let origin = match raw.to_str() {
                Ok(s) => s,
                Err(_) => return reject_json(StatusCode::FORBIDDEN, "forbidden: cross-site origin"),
            };
            if origin.is_empty() {
                None
            } else if is_local_origin(origin) {
                Some(origin.to_owned())
            } else {
                return reject_json(StatusCode::FORBIDDEN, "forbidden: cross-site origin");
            }
        }
    };

    // Stage 4: OPTIONS preflight.
    if req.method() == Method::OPTIONS {
        let mut res = Response::new(Body::empty());
        *res.status_mut() = StatusCode::NO_CONTENT;
        let headers = res.headers_mut();
        headers.insert(VARY, HeaderValue::from_static("Origin"));
        headers.insert(
            ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, OPTIONS"),
        );
        headers.insert(
            ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Content-Type, Authorization"),
        );
        if let Some(val) = echo_origin
            .as_deref()
            .and_then(|origin| HeaderValue::from_str(origin).ok())
        {
            headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, val);
        }
        return res;
    }

    // Stage 5: /api/ime/* shared-secret gate (/api/status is not gated).
    let secret = config.shared_secret.as_deref().filter(|s| !s.is_empty());
    if let (true, Some(secret)) = (req.uri().path().starts_with("/api/ime/"), secret) {
        let expected = format!("Bearer {secret}");
        let authorized = req
            .headers()
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(|v| v == expected)
            .unwrap_or(false);
        if !authorized {
            return reject_json(StatusCode::UNAUTHORIZED, "IME 接口未授权");
        }
    }

    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers.insert(VARY, HeaderValue::from_static("Origin"));
    if let Some(val) = echo_origin
        .as_deref()
        .and_then(|origin| HeaderValue::from_str(origin).ok())
    {
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, val);
    }
    res
}
