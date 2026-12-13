//! Persistent multi-socket CDP WebSocket connection pool keyed by `ws_url` (or `base_ws#target=id`).
//! Supports up to 6 concurrent pooled sockets per key (24 total) so parallel `multi_tab_extract`
//! on Chrome 136-158+ reuses sockets cleanly without contention, preserves attached `session_id`
//! and `enabled_domains` bitmasks across calls (eliminating redundant Target.attachToTarget,
//! Target.detachFromTarget, Page.enable, DOM.enable, and Runtime.enable round-trips), evicts
//! idle sockets >180s, and supports transparent reconnect on Chrome restart or tab navigation.

use std::collections::HashMap;
use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;
use tungstenite::WebSocket;

const MAX_POOLED: usize = 24;
const MAX_PER_KEY: usize = 6;
const IDLE_TTL: Duration = Duration::from_secs(180);

/// Bitmask flags for CDP domains already enabled on a pooled WebSocket/session.
pub const DOMAIN_PAGE: u8 = 1 << 0;
pub const DOMAIN_DOM: u8 = 1 << 1;
pub const DOMAIN_RUNTIME: u8 = 1 << 2;
pub const DOMAIN_NETWORK: u8 = 1 << 3;
/// Resident `window.__wmcp` helper runtime installed (and registered for new documents).
pub const DOMAIN_HELPERS: u8 = 1 << 4;

pub struct PooledSocket {
    pub sock: WebSocket<TcpStream>,
    pub next_id: i64,
    pub last_used: Instant,
    pub enabled_domains: u8,
    pub session_id: Option<String>,
    pub execution_context_id: Option<i64>,
}

fn close_sockets_fast(sockets: Vec<WebSocket<TcpStream>>) {
    for mut s in sockets {
        let _ = s.get_ref().set_write_timeout(Some(Duration::from_millis(100)));
        let _ = s.get_ref().set_read_timeout(Some(Duration::from_millis(100)));
        let _ = s.close(None);
    }
}

static POOL: OnceLock<Mutex<HashMap<String, Vec<PooledSocket>>>> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static RECONNECTS: AtomicU64 = AtomicU64::new(0);

fn pool() -> &'static Mutex<HashMap<String, Vec<PooledSocket>>> {
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn prune_expired(
    map: &mut HashMap<String, Vec<PooledSocket>>,
    now: Instant,
    to_close: &mut Vec<WebSocket<TcpStream>>,
) {
    for vec in map.values_mut() {
        let mut i = 0;
        while i < vec.len() {
            if now.duration_since(vec[i].last_used) >= IDLE_TTL {
                to_close.push(vec.remove(i).sock);
            } else {
                i += 1;
            }
        }
    }
    map.retain(|_, v| !v.is_empty());
}

fn total_open(map: &HashMap<String, Vec<PooledSocket>>) -> usize {
    map.values().map(|v| v.len()).sum()
}

/// Fast-path loopback SocketAddr resolution avoids getaddrinfo() DNS syscalls on 127.0.0.1/localhost/::1.
fn resolve_ws_addr(host: &str, port: u16) -> Result<SocketAddr, String> {
    if host == "127.0.0.1" || host == "localhost" {
        return Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port));
    }
    if host == "::1" || host == "[::1]" {
        return Ok(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port));
    }
    if let Ok(ip) = host.trim_matches(|c| c == '[' || c == ']').parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }
    use std::net::ToSocketAddrs;
    let addr = format!("{host}:{port}");
    addr.to_socket_addrs()
        .map_err(|e| format!("resolve {addr}: {e}"))?
        .next()
        .ok_or_else(|| format!("no address resolved for {addr}"))
}

/// Configures a CDP TCP socket for bare-metal latency: immediately enables `TCP_NODELAY`
/// so Nagle/Delayed-ACK never stalls small JSON-RPC frames, and applies read/write timeouts.
pub(crate) fn configure_tcp_stream(stream: &TcpStream, timeout_ms: u64) {
    let _ = stream.set_nodelay(true);
    let to = Some(Duration::from_millis(timeout_ms));
    let _ = stream.set_read_timeout(to);
    let _ = stream.set_write_timeout(to);
}

/// Writes a JSON-escaped string body (without surrounding quotes) directly into `buf`
/// using slice copies between escape characters.
fn write_json_escaped_inner(buf: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    let mut last = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        let esc: Option<&[u8]> = match b {
            b'"' => Some(b"\\\""),
            b'\\' => Some(b"\\\\"),
            b'\n' => Some(b"\\n"),
            b'\r' => Some(b"\\r"),
            b'\t' => Some(b"\\t"),
            0x08 => Some(b"\\b"),
            0x0c => Some(b"\\f"),
            0x00..=0x1f => {
                if last < i {
                    buf.extend_from_slice(&bytes[last..i]);
                }
                let _ = write!(buf, "\\u{:04x}", b);
                last = i + 1;
                continue;
            }
            _ => None,
        };
        if let Some(e) = esc {
            if last < i {
                buf.extend_from_slice(&bytes[last..i]);
            }
            buf.extend_from_slice(e);
            last = i + 1;
        }
    }
    if last < bytes.len() {
        buf.extend_from_slice(&bytes[last..]);
    }
}

/// Encodes a CDP JSON-RPC request directly into a pre-sized reusable byte buffer without
/// allocating an intermediate `serde_json::Value` map or cloning `params`.
pub(crate) fn encode_cdp_request(
    id: i64,
    method: &str,
    params: &Value,
    session_id: Option<&str>,
    buf: &mut Vec<u8>,
) -> Result<(), String> {
    buf.clear();
    buf.reserve(96 + method.len() + session_id.map_or(0, |s| s.len() + 16));
    let _ = write!(buf, "{{\"id\":{id},\"method\":\"");
    write_json_escaped_inner(buf, method);
    buf.extend_from_slice(b"\",\"params\":");
    serde_json::to_writer(&mut *buf, params).map_err(|e| format!("cdp encode params: {e}"))?;
    if let Some(sid) = session_id {
        buf.extend_from_slice(b",\"sessionId\":\"");
        write_json_escaped_inner(buf, sid);
        buf.push(b'"');
    }
    buf.push(b'}');
    Ok(())
}

/// Encodes a `Runtime.evaluate` CDP JSON-RPC frame directly into a pre-sized buffer with zero
/// `serde_json::Value` allocations. When `guarded` is true, wraps `expr` inline with the
/// `globalThis.__wmcp` v2 presence guard without allocating an intermediate `String`.
pub(crate) fn encode_runtime_evaluate(
    id: i64,
    expr: &str,
    return_by_value: bool,
    await_promise: bool,
    context_id: Option<i64>,
    session_id: Option<&str>,
    guarded: bool,
    buf: &mut Vec<u8>,
) -> Result<(), String> {
    buf.clear();
    let extra = if guarded { 88 } else { 0 };
    buf.reserve(160 + extra + expr.len() + (expr.len() >> 4));
    let _ = write!(
        buf,
        "{{\"id\":{id},\"method\":\"Runtime.evaluate\",\"params\":{{\"expression\":\""
    );
    if guarded {
        buf.extend_from_slice(b"((globalThis.__wmcp&&globalThis.__wmcp.v===2)?(");
        write_json_escaped_inner(buf, expr);
        buf.extend_from_slice(b"):'__WMCP_NEED_HELPERS__')");
    } else {
        write_json_escaped_inner(buf, expr);
    }
    buf.extend_from_slice(b"\",\"returnByValue\":");
    buf.extend_from_slice(if return_by_value { b"true" } else { b"false" });
    buf.extend_from_slice(b",\"awaitPromise\":");
    buf.extend_from_slice(if await_promise { b"true" } else { b"false" });
    if let Some(cid) = context_id {
        let _ = write!(buf, ",\"contextId\":{cid}");
    }
    buf.push(b'}');
    if let Some(sid) = session_id {
        buf.extend_from_slice(b",\"sessionId\":\"");
        write_json_escaped_inner(buf, sid);
        buf.push(b'"');
    }
    buf.push(b'}');
    Ok(())
}

pub fn connect_fresh(ws_url: &str, timeout_ms: u64) -> Result<WebSocket<TcpStream>, String> {
    if ws_url.is_empty() {
        return Err("Tab has no webSocketDebuggerUrl (another debugger may already be attached).".into());
    }
    let u = url::Url::parse(ws_url).map_err(|e| format!("bad ws url: {e}"))?;
    let host = u.host_str().unwrap_or("127.0.0.1");
    let port = u.port().unwrap_or(9222);
    let sock_addr = resolve_ws_addr(host, port)?;
    let conn_to = Duration::from_millis(timeout_ms.clamp(250, 5000));
    let stream = TcpStream::connect_timeout(&sock_addr, conn_to)
        .map_err(|e| format!("cdp connect failed: {e}"))?;
    configure_tcp_stream(&stream, timeout_ms);
    let (sock, _) = tungstenite::client::client(ws_url, stream)
        .map_err(|e| format!("cdp handshake: {e}"))?;
    Ok(sock)
}

/// Checks out an existing live socket from the pool or opens a new one.
/// Returns `(sock, next_id, was_pooled)`.
pub fn checkout(ws_url: &str, timeout_ms: u64) -> Result<(WebSocket<TcpStream>, i64, bool), String> {
    let (sock, next_id, was_pooled, _) = checkout_with_domains(ws_url, timeout_ms)?;
    Ok((sock, next_id, was_pooled))
}

pub fn checkout_session_ctx(
    pool_key: &str,
    connect_url: &str,
    timeout_ms: u64,
) -> Result<(WebSocket<TcpStream>, i64, bool, u8, Option<String>, Option<i64>), String> {
    let now = Instant::now();
    let mut to_close = Vec::new();
    let hit = {
        let mut map = crate::util::lock_or_recover(pool());
        prune_expired(&mut map, now, &mut to_close);
        if let Some(vec) = map.get_mut(pool_key) {
            let entry = vec.pop();
            if vec.is_empty() {
                map.remove(pool_key);
            }
            entry
        } else {
            None
        }
    };
    close_sockets_fast(to_close);
    if let Some(entry) = hit {
        configure_tcp_stream(entry.sock.get_ref(), timeout_ms);
        HITS.fetch_add(1, Ordering::Relaxed);
        return Ok((
            entry.sock,
            entry.next_id,
            true,
            entry.enabled_domains,
            entry.session_id,
            entry.execution_context_id,
        ));
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    let sock = connect_fresh(connect_url, timeout_ms)?;
    Ok((sock, 1, false, 0, None, None))
}

pub fn checkout_session(
    pool_key: &str,
    connect_url: &str,
    timeout_ms: u64,
) -> Result<(WebSocket<TcpStream>, i64, bool, u8, Option<String>), String> {
    let (s, id, p, d, sid, _) = checkout_session_ctx(pool_key, connect_url, timeout_ms)?;
    Ok((s, id, p, d, sid))
}

pub fn checkout_with_domains(
    ws_url: &str,
    timeout_ms: u64,
) -> Result<(WebSocket<TcpStream>, i64, bool, u8), String> {
    let (s, id, p, d, _) = checkout_session(ws_url, ws_url, timeout_ms)?;
    Ok((s, id, p, d))
}

/// Returns a healthy socket to the pool for reuse, enforcing MAX_PER_KEY and MAX_POOLED.
pub fn checkin(ws_url: String, sock: WebSocket<TcpStream>, next_id: i64) {
    checkin_with_domains(ws_url, sock, next_id, 0);
}

pub fn checkin_session_ctx(
    pool_key: String,
    sock: WebSocket<TcpStream>,
    next_id: i64,
    enabled_domains: u8,
    session_id: Option<String>,
    execution_context_id: Option<i64>,
) {
    let now = Instant::now();
    let mut to_close = Vec::new();
    {
        let mut map = crate::util::lock_or_recover(pool());
        prune_expired(&mut map, now, &mut to_close);
        if map.get(&pool_key).map(|v| v.len()).unwrap_or(0) >= MAX_PER_KEY {
            to_close.push(sock);
        } else {
            if total_open(&map) >= MAX_POOLED {
                let oldest = map
                    .iter()
                    .filter_map(|(k, v)| v.first().map(|e| (k.clone(), e.last_used)))
                    .min_by_key(|(_, ts)| *ts)
                    .map(|(k, _)| k);
                if let Some(ok) = oldest {
                    if let Some(vec) = map.get_mut(&ok) {
                        if !vec.is_empty() {
                            to_close.push(vec.remove(0).sock);
                        }
                        if vec.is_empty() {
                            map.remove(&ok);
                        }
                    }
                }
            }
            map.entry(pool_key).or_default().push(PooledSocket {
                sock,
                next_id,
                last_used: now,
                enabled_domains,
                session_id,
                execution_context_id,
            });
        }
    }
    close_sockets_fast(to_close);
}

pub fn checkin_session(
    pool_key: String,
    sock: WebSocket<TcpStream>,
    next_id: i64,
    enabled_domains: u8,
    session_id: Option<String>,
) {
    checkin_session_ctx(pool_key, sock, next_id, enabled_domains, session_id, None);
}

pub fn checkin_with_domains(
    ws_url: String,
    sock: WebSocket<TcpStream>,
    next_id: i64,
    enabled_domains: u8,
) {
    checkin_session(ws_url, sock, next_id, enabled_domains, None);
}

/// Explicitly evicts and closes all pooled sockets for `ws_url`.
pub fn evict(ws_url: &str) {
    let to_close: Vec<WebSocket<TcpStream>> = {
        let mut map = crate::util::lock_or_recover(pool());
        map.remove(ws_url)
            .map(|vec| vec.into_iter().map(|e| e.sock).collect())
            .unwrap_or_default()
    };
    close_sockets_fast(to_close);
}

/// Evicts all pooled sockets associated with a closed tab/target id
/// (matches both `.../devtools/page/<id>` and `...#target=<id>`).
pub fn evict_target(target_id: &str) {
    if target_id.is_empty() {
        return;
    }
    let to_close: Vec<WebSocket<TcpStream>> = {
        let mut map = crate::util::lock_or_recover(pool());
        let keys: Vec<String> = map
            .keys()
            .filter(|k| k.ends_with(target_id) || k.contains(target_id))
            .cloned()
            .collect();
        let mut out = Vec::new();
        for k in keys {
            if let Some(vec) = map.remove(&k) {
                out.extend(vec.into_iter().map(|e| e.sock));
            }
        }
        out
    };
    close_sockets_fast(to_close);
}

pub fn note_reconnect() {
    RECONNECTS.fetch_add(1, Ordering::Relaxed);
}

pub fn stats() -> (usize, u64, u64, u64) {
    let open = pool().lock().map(|m| total_open(&m)).unwrap_or(0);
    (
        open,
        HITS.load(Ordering::Relaxed),
        MISSES.load(Ordering::Relaxed),
        RECONNECTS.load(Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn test_resolve_ws_addr_loopback_fast_path() {
        let a = resolve_ws_addr("127.0.0.1", 9222).unwrap();
        assert_eq!(a, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9222));
        let b = resolve_ws_addr("localhost", 19222).unwrap();
        assert_eq!(b, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 19222));
        let c = resolve_ws_addr("::1", 9222).unwrap();
        assert_eq!(c, SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 9222));
    }

    #[test]
    fn test_domain_bitmasks_distinct() {
        let all = DOMAIN_PAGE | DOMAIN_DOM | DOMAIN_RUNTIME | DOMAIN_NETWORK | DOMAIN_HELPERS;
        assert_eq!(all.count_ones(), 5);
    }

    #[test]
    fn test_tcp_nodelay_enabled_on_configure_and_connect_fresh() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut ws = tungstenite::accept(stream).expect("ws accept");
            let _ = ws.close(None);
        });

        let ws_url = format!("ws://127.0.0.1:{port}/devtools/page/nodelay-test");
        let mut ws = connect_fresh(&ws_url, 2000).expect("connect_fresh");
        assert!(
            ws.get_ref().nodelay().expect("query TCP_NODELAY"),
            "TCP_NODELAY must be enabled on every CDP WebSocket stream"
        );
        assert_eq!(ws.get_ref().read_timeout().unwrap(), Some(Duration::from_millis(2000)));
        assert_eq!(ws.get_ref().write_timeout().unwrap(), Some(Duration::from_millis(2000)));
        let _ = ws.close(None);
        srv.join().expect("server thread");
    }

    #[test]
    fn test_presized_cdp_json_encoders_produce_valid_rpc() {
        let mut buf = Vec::with_capacity(256);
        let params = serde_json::json!({"url": "https://example.com/a\"b\\c\n"});
        encode_cdp_request(7, "Page.navigate", &params, Some("sess-42"), &mut buf).unwrap();
        let parsed: Value = serde_json::from_slice(&buf).expect("valid json rpc");
        assert_eq!(parsed["id"], 7);
        assert_eq!(parsed["method"], "Page.navigate");
        assert_eq!(parsed["sessionId"], "sess-42");
        assert_eq!(parsed["params"]["url"], "https://example.com/a\"b\\c\n");

        encode_runtime_evaluate(
            8,
            "document.querySelector(\"#id\").textContent",
            true,
            false,
            Some(99),
            Some("sess-42"),
            false,
            &mut buf,
        )
        .unwrap();
        let eval_v: Value = serde_json::from_slice(&buf).expect("valid eval json");
        assert_eq!(eval_v["id"], 8);
        assert_eq!(eval_v["method"], "Runtime.evaluate");
        assert_eq!(eval_v["params"]["expression"], "document.querySelector(\"#id\").textContent");
        assert_eq!(eval_v["params"]["returnByValue"], true);
        assert_eq!(eval_v["params"]["awaitPromise"], false);
        assert_eq!(eval_v["params"]["contextId"], 99);
        assert_eq!(eval_v["sessionId"], "sess-42");

        encode_runtime_evaluate(9, "1+2", true, true, None, None, true, &mut buf).unwrap();
        let guarded_v: Value = serde_json::from_slice(&buf).expect("valid guarded eval json");
        assert_eq!(
            guarded_v["params"]["expression"],
            "((globalThis.__wmcp&&globalThis.__wmcp.v===2)?(1+2):'__WMCP_NEED_HELPERS__')"
        );
        assert_eq!(guarded_v["params"]["awaitPromise"], true);
        assert!(guarded_v.get("sessionId").is_none());
        assert!(guarded_v["params"].get("contextId").is_none());
    }
}
