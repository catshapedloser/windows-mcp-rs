//! Persistent multi-socket CDP WebSocket connection pool keyed by `ws_url`.
//! Supports up to 6 concurrent pooled sockets per `ws_url` (24 total) so parallel `multi_tab_extract`
//! on Chrome 136-158+ reuses sockets cleanly without contention, evicts idle sockets >120s, and
//! supports transparent reconnect on Chrome restart or tab navigation.

use std::collections::HashMap;
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use tungstenite::WebSocket;

const MAX_POOLED: usize = 24;
const MAX_PER_KEY: usize = 6;
const IDLE_TTL: Duration = Duration::from_secs(120);

pub struct PooledSocket {
    pub sock: WebSocket<TcpStream>,
    pub next_id: i64,
    pub last_used: Instant,
}

static POOL: OnceLock<Mutex<HashMap<String, Vec<PooledSocket>>>> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static RECONNECTS: AtomicU64 = AtomicU64::new(0);

fn pool() -> &'static Mutex<HashMap<String, Vec<PooledSocket>>> {
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn prune_expired(map: &mut HashMap<String, Vec<PooledSocket>>, now: Instant) {
    for vec in map.values_mut() {
        vec.retain(|e| now.duration_since(e.last_used) < IDLE_TTL);
    }
    map.retain(|_, v| !v.is_empty());
}

fn total_open(map: &HashMap<String, Vec<PooledSocket>>) -> usize {
    map.values().map(|v| v.len()).sum()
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
        prune_expired(&mut map, now);
        if let Some(vec) = map.get_mut(ws_url) {
            if let Some(entry) = vec.pop() {
                if vec.is_empty() {
                    map.remove(ws_url);
                }
                let _ = entry.sock.get_ref().set_read_timeout(Some(Duration::from_millis(timeout_ms)));
                let _ = entry.sock.get_ref().set_write_timeout(Some(Duration::from_millis(timeout_ms)));
                HITS.fetch_add(1, Ordering::Relaxed);
                return Ok((entry.sock, entry.next_id, true));
            }
        }
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    let sock = connect_fresh(ws_url, timeout_ms)?;
    Ok((sock, 1, false))
}

/// Returns a healthy socket to the pool for reuse, enforcing MAX_PER_KEY and MAX_POOLED.
pub fn checkin(ws_url: String, mut sock: WebSocket<TcpStream>, next_id: i64) {
    let now = Instant::now();
    if let Ok(mut map) = pool().lock() {
        prune_expired(&mut map, now);
        if map.get(&ws_url).map(|v| v.len()).unwrap_or(0) >= MAX_PER_KEY {
            let _ = sock.close(None);
            return;
        }
        if total_open(&map) >= MAX_POOLED {
            // Evict oldest socket globally
            let oldest = map
                .iter()
                .filter_map(|(k, v)| v.first().map(|e| (k.clone(), e.last_used)))
                .min_by_key(|(_, ts)| *ts)
                .map(|(k, _)| k);
            if let Some(ok) = oldest {
                if let Some(vec) = map.get_mut(&ok) {
                    if !vec.is_empty() {
                        let mut evicted = vec.remove(0);
                        let _ = evicted.sock.close(None);
                    }
                    if vec.is_empty() {
                        map.remove(&ok);
                    }
                }
            }
        }
        map.entry(ws_url).or_default().push(PooledSocket {
            sock,
            next_id,
            last_used: now,
        });
    }
}

/// Explicitly evicts and closes all pooled sockets for `ws_url`.
pub fn evict(ws_url: &str) {
    if let Ok(mut map) = pool().lock() {
        if let Some(vec) = map.remove(ws_url) {
            for mut entry in vec {
                let _ = entry.sock.close(None);
            }
        }
    }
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
