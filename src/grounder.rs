//! `[FF-03]` / `[NS-03]` Opt-in Tier 2.5 Pointer Grounding Lane.
//!
//! Strictly off by default (`MCP_GROUNDER_URL` unset -> immediate `None`, zero overhead).
//! When enabled, validates endpoint via `targeting::is_allowed_pointer_grounder_url`,
//! enforces `PrivacyGuard::check_frontmost_sensitive()` before capturing or sending any pixels,
//! and enforces a hard timeout (`MCP_GROUNDER_TIMEOUT_MS`, default `120ms`).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct GrounderConfig {
    pub url: String,
    pub model: String,
    pub timeout_ms: u64,
}

/// Reads optional pointer grounder configuration from environment.
/// Returns `None` immediately (zero network/allocation overhead) when `MCP_GROUNDER_URL` is unset.
pub fn config_from_env() -> Option<GrounderConfig> {
    let raw_url = std::env::var("MCP_GROUNDER_URL").ok()?;
    let url = raw_url.trim().to_string();
    if url.is_empty() {
        return None;
    }
    if !crate::targeting::is_allowed_pointer_grounder_url(&url) {
        return None;
    }
    let model = std::env::var("MCP_GROUNDER_MODEL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "grounder-v1".to_string());
    let timeout_ms = std::env::var("MCP_GROUNDER_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(120)
        .clamp(20, 5_000);
    Some(GrounderConfig {
        url,
        model,
        timeout_ms,
    })
}

/// Queries an explicit pointer grounder endpoint synchronously with PrivacyGuard gating
/// and a hard timeout. Returns `Some([x, y])` on a valid JSON hit, `None` on block/error/timeout.
pub fn query_pointer_grounder_with_cfg(
    cfg: &GrounderConfig,
    query: &str,
    image_b64: Option<&str>,
) -> Option<[i32; 2]> {
    if query.trim().is_empty() {
        return None;
    }
    if !crate::targeting::is_allowed_pointer_grounder_url(&cfg.url) {
        return None;
    }
    // `[NS-03]` Mandatory PrivacyGuard check before sending any query or pixels.
    if crate::privacy::global().check_frontmost_sensitive().is_some() {
        return None;
    }

    let parsed = url::Url::parse(&cfg.url).ok()?;
    let timeout = Duration::from_millis(cfg.timeout_ms);
    let body = serde_json::json!({
        "query": query,
        "model": cfg.model,
        "image_b64": image_b64.unwrap_or(""),
    })
    .to_string();

    if parsed.scheme() == "http" {
        let host = parsed.host_str()?;
        let port = parsed.port_or_known_default().unwrap_or(80);
        let addr_str = if host.starts_with('[') {
            format!("{host}:{port}")
        } else {
            format!("{host}:{port}")
        };
        let addrs: Vec<std::net::SocketAddr> =
            std::net::ToSocketAddrs::to_socket_addrs(&addr_str).ok()?.collect();
        let sock_addr = *addrs.first()?;
        let mut stream = TcpStream::connect_timeout(&sock_addr, timeout).ok()?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));

        let path = match parsed.query() {
            Some(q) => format!("{}?{}", parsed.path(), q),
            None => parsed.path().to_string(),
        };
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).ok()?;
        let mut resp = Vec::with_capacity(512);
        let _ = stream.read_to_end(&mut resp);
        let text = String::from_utf8_lossy(&resp);
        let json_body = text.split("\r\n\r\n").nth(1).unwrap_or(text.as_ref()).trim();
        return parse_grounder_response(json_body);
    }

    None
}

/// Convenience entry point reading `MCP_GROUNDER_URL` from the environment (zero overhead when unset).
pub fn query_pointer_grounder_env(query: &str, image_b64: Option<&str>) -> Option<[i32; 2]> {
    let cfg = config_from_env()?;
    query_pointer_grounder_with_cfg(&cfg, query, image_b64)
}

fn parse_grounder_response(json_body: &str) -> Option<[i32; 2]> {
    let v: serde_json::Value = serde_json::from_str(json_body).ok()?;
    if let (Some(x), Some(y)) = (
        v.get("x").and_then(|n| n.as_i64()),
        v.get("y").and_then(|n| n.as_i64()),
    ) {
        return Some([x as i32, y as i32]);
    }
    if let Some(arr) = v.get("point").and_then(|p| p.as_array()) {
        if arr.len() == 2 {
            let x = arr[0].as_i64()? as i32;
            let y = arr[1].as_i64()? as i32;
            return Some([x, y]);
        }
    }
    None
}
