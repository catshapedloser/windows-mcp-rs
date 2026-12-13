//! Persistent multi-socket CDP WebSocket connection pool keyed by `ws_url` (or `base_ws#target=id`).
//! Supports up to 6 concurrent pooled sockets per key (24 total) so parallel `multi_tab_extract`
//! on Chrome 136-158+ reuses sockets cleanly without contention, preserves attached `session_id`
//! and `enabled_domains` bitmasks across calls (eliminating redundant Target.attachToTarget,
//! Target.detachFromTarget, Page.enable, DOM.enable, and Runtime.enable round-trips), evicts
//! idle sockets >180s, and supports transparent reconnect on Chrome restart or tab navigation.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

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
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(Duration::from_millis(timeout_ms))).ok();
    stream.set_write_timeout(Some(Duration::from_millis(timeout_ms))).ok();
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
        let _ = entry.sock.get_ref().set_read_timeout(Some(Duration::from_millis(timeout_ms)));
        let _ = entry.sock.get_ref().set_write_timeout(Some(Duration::from_millis(timeout_ms)));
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
}
