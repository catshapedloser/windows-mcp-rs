//! Persistent CDP WebSocket connection pool keyed by `ws_url`.
//! Eliminates repeated TCP + WebSocket handshake overhead across long multi-step browser sessions,
//! bounds open file descriptors (evicts idle sockets >120s or >24 pooled entries), and supports
//! transparent reconnect on Chrome restart or tab navigation.

use std::collections::HashMap;
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use tungstenite::WebSocket;

const MAX_POOLED: usize = 24;
const IDLE_TTL: Duration = Duration::from_secs(120);

pub struct PooledSocket {
    pub sock: WebSocket<TcpStream>,
    pub next_id: i64,
    pub last_used: Instant,
}

static POOL: OnceLock<Mutex<HashMap<String, PooledSocket>>> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static RECONNECTS: AtomicU64 = AtomicU64::new(0);

fn pool() -> &'static Mutex<HashMap<String, PooledSocket>> {
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn connect_fresh(ws_url: &str, timeout_ms: u64) -> Result<WebSocket<TcpStream>, String> {
    if ws_url.is_empty() {
        return Err("Tab has no webSocketDebuggerUrl (another debugger may already be attached).".into());
    }
    let u = url::Url::parse(ws_url).map_err(|e| format!("bad ws url: {e}"))?;
    use std::net::ToSocketAddrs;
    let addr = format!("{}:{}", u.host_str().unwrap_or("127.0.0.1"), u.port().unwrap_or(9222));
    let sock_addr = addr
        .to_socket_addrs()
        .map_err(|e| format!("resolve {addr}: {e}"))?
        .next()
        .ok_or_else(|| format!("no address resolved for {addr}"))?;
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
    let now = Instant::now();
    if let Ok(mut map) = pool().lock() {
        // Prune expired entries opportunistically
        map.retain(|_, v| now.duration_since(v.last_used) < IDLE_TTL);
        if let Some(entry) = map.remove(ws_url) {
            let _ = entry.sock.get_ref().set_read_timeout(Some(Duration::from_millis(timeout_ms)));
            let _ = entry.sock.get_ref().set_write_timeout(Some(Duration::from_millis(timeout_ms)));
            HITS.fetch_add(1, Ordering::Relaxed);
            return Ok((entry.sock, entry.next_id, true));
        }
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    let sock = connect_fresh(ws_url, timeout_ms)?;
    Ok((sock, 1, false))
}

/// Returns a healthy socket to the pool for reuse, enforcing MAX_POOLED.
pub fn checkin(ws_url: String, sock: WebSocket<TcpStream>, next_id: i64) {
    let now = Instant::now();
    if let Ok(mut map) = pool().lock() {
        map.retain(|_, v| now.duration_since(v.last_used) < IDLE_TTL);
        if map.len() >= MAX_POOLED {
            // Evict oldest entry to keep FD count strictly bounded
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
            {
                if let Some(mut evicted) = map.remove(&oldest_key) {
                    let _ = evicted.sock.close(None);
                }
            }
        }
        map.insert(
            ws_url,
            PooledSocket {
                sock,
                next_id,
                last_used: now,
            },
        );
    }
}

/// Explicitly evicts and closes any pooled socket for `ws_url` (e.g. on tab close).
pub fn evict(ws_url: &str) {
    if let Ok(mut map) = pool().lock() {
        if let Some(mut entry) = map.remove(ws_url) {
            let _ = entry.sock.close(None);
        }
    }
}

pub fn note_reconnect() {
    RECONNECTS.fetch_add(1, Ordering::Relaxed);
}

pub fn stats() -> (usize, u64, u64, u64) {
    let open = pool().lock().map(|m| m.len()).unwrap_or(0);
    (
        open,
        HITS.load(Ordering::Relaxed),
        MISSES.load(Ordering::Relaxed),
        RECONNECTS.load(Ordering::Relaxed),
    )
}
