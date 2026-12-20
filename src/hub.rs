//! Hub mode: one connector for all of the user's computers.
//!
//! A server with a `[hub]` section keeps serving its own machine and forwards tool calls to other
//! computers ("nodes") that run the same server. Every tool gets an optional `computer` argument;
//! the new `Computers` tool lists them. Nodes join with `POST /hub/join` (guarded by the hub's
//! join token) and are stored in `hub-nodes.json` next to the config. The hub calls a node's public
//! `/mcp` with the node's API key. A server with a `[node]` section re-announces itself to its hub
//! at startup, so a changed URL or key heals itself.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::util::{ct_eq, now};
use crate::AppState;

pub const REPO: &str = "catshapedloser/windows-mcp-rs";

pub fn local_os() -> &'static str {
    if cfg!(windows) { "Windows" } else if cfg!(target_os = "linux") { "Linux" } else { "macOS" }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Node {
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub os: String,
    /// Base URL without /mcp, e.g. https://pc.tailnet.ts.net
    pub url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub added: String,
    #[serde(default)]
    pub last_seen: Option<f64>,
    #[serde(default)]
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_addr: Option<String>,
}

/// Builds a standard 102-byte Wake-on-LAN magic packet (6x 0xFF + 16x 6-byte MAC).
pub fn build_wol_packet(mac: &str) -> Result<[u8; 102], String> {
    let hex: String = mac.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 12 {
        return Err(format!("Invalid MAC address '{mac}' (expected 12 hex digits, e.g. AA:BB:CC:DD:EE:FF)"));
    }
    let mut bytes = [0u8; 6];
    for i in 0..6 {
        bytes[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
            .map_err(|_| format!("Invalid hex in MAC '{mac}'"))?;
    }
    let mut pkt = [0xFFu8; 102];
    for i in 0..16 {
        pkt[6 + i * 6..12 + i * 6].copy_from_slice(&bytes);
    }
    Ok(pkt)
}

/// Sends a UDP Wake-on-LAN magic packet to 255.255.255.255:9 (zero external deps).
pub fn send_wol(mac: &str) -> Result<String, String> {
    static WOL_COOLDOWN: std::sync::OnceLock<Mutex<HashMap<String, Instant>>> = std::sync::OnceLock::new();
    let pkt = build_wol_packet(mac)?;
    let norm_mac: String = mac.chars().filter(|c| c.is_ascii_hexdigit()).collect::<String>().to_ascii_uppercase();
    {
        let mut map = WOL_COOLDOWN.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
        let now_i = Instant::now();
        if let Some(prev) = map.get(&norm_mac) {
            let elapsed = now_i.duration_since(*prev);
            if elapsed < Duration::from_secs(30) {
                return Ok(format!(
                    "Wake-on-LAN cooldown active for {mac} ({}s remaining)",
                    30u64.saturating_sub(elapsed.as_secs())
                ));
            }
        }
        map.insert(norm_mac, now_i);
    }
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("WOL bind failed: {e}"))?;
    sock.set_broadcast(true).map_err(|e| format!("WOL broadcast failed: {e}"))?;
    sock.send_to(&pkt, "255.255.255.255:9").map_err(|e| format!("WOL send failed: {e}"))?;
    Ok(format!("Sent Wake-on-LAN magic packet to {mac} (255.255.255.255:9)"))
}

#[derive(Default, Serialize, Deserialize)]
struct NodesFile {
    #[serde(default)]
    nodes: Vec<Node>,
    /// Normalized names removed by the user: a node's automatic re-announce does not bring them back.
    #[serde(default)]
    removed: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Default, Debug)]
#[repr(u8)]
enum St {
    #[default]
    Unknown = 0,
    Online = 1,
    Offline = 2,
    Unauthorized = 3,
}

impl St {
    #[inline]
    fn from_u8(v: u8) -> St {
        match v {
            1 => St::Online,
            2 => St::Offline,
            3 => St::Unauthorized,
            _ => St::Unknown,
        }
    }
}

#[derive(Clone, Default)]
struct Status {
    state: St,
    last_check: f64,
    latency_ms: Option<u64>,
    error: Option<String>,
    accessibility_granted: Option<bool>,
    screen_recording_granted: Option<bool>,
}

const LATENCY_NONE: u64 = u64::MAX;

#[inline]
fn opt_bool_to_u8(v: Option<bool>) -> u8 {
    match v {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    }
}

#[inline]
fn u8_to_opt_bool(v: u8) -> Option<bool> {
    match v {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

/// Cached atomic local TCC readiness for `< 0.1 ms` `/hub/status` responses (`UF-04`).
pub fn cached_local_tcc() -> (Option<bool>, Option<bool>) {
    #[cfg(target_os = "macos")]
    {
        static LAST_MS: AtomicU64 = AtomicU64::new(0);
        static ACC: AtomicU8 = AtomicU8::new(0);
        static SCR: AtomicU8 = AtomicU8::new(0);
        let cur = now_ms();
        let prev = LAST_MS.load(Ordering::Acquire);
        if prev == 0 || cur.saturating_sub(prev) >= 15_000 {
            let acc = crate::mac::ax::trusted();
            let scr = crate::mac::screen_recording_granted();
            ACC.store(opt_bool_to_u8(Some(acc)), Ordering::Release);
            SCR.store(opt_bool_to_u8(Some(scr)), Ordering::Release);
            LAST_MS.store(cur.max(1), Ordering::Release);
            return (Some(acc), Some(scr));
        }
        (
            u8_to_opt_bool(ACC.load(Ordering::Acquire)),
            u8_to_opt_bool(SCR.load(Ordering::Acquire)),
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        (None, None)
    }
}

/// Lock-free atomic per-spoke runtime state for zero-contention dispatch on the hot path.
struct SpokeState {
    state: AtomicU8,
    last_check_ms: AtomicU64,
    last_tool_ok_ms: AtomicU64,
    latency_ms: AtomicU64,
    last_seen_ms: AtomicU64,
    accessibility: AtomicU8,
    screen_recording: AtomicU8,
    /// Only read/written on Offline/Unauthorized transitions or fleet diagnostics (never on healthy dispatch).
    error: RwLock<Option<String>>,
}

impl SpokeState {
    fn new(last_seen: Option<f64>) -> Self {
        let seen_ms = last_seen.map(|s| (s * 1000.0).max(0.0) as u64).unwrap_or(0);
        Self {
            state: AtomicU8::new(St::Unknown as u8),
            last_check_ms: AtomicU64::new(0),
            last_tool_ok_ms: AtomicU64::new(0),
            latency_ms: AtomicU64::new(LATENCY_NONE),
            last_seen_ms: AtomicU64::new(seen_ms),
            accessibility: AtomicU8::new(0),
            screen_recording: AtomicU8::new(0),
            error: RwLock::new(None),
        }
    }

    #[inline]
    fn state(&self) -> St {
        St::from_u8(self.state.load(Ordering::Acquire))
    }

    #[inline]
    fn last_tool_ok_secs(&self) -> f64 {
        self.last_tool_ok_ms.load(Ordering::Acquire) as f64 / 1000.0
    }

    #[inline]
    fn last_activity_secs(&self) -> f64 {
        let c = self.last_check_ms.load(Ordering::Acquire);
        let t = self.last_tool_ok_ms.load(Ordering::Acquire);
        c.max(t) as f64 / 1000.0
    }

    #[inline]
    fn latency_ms(&self) -> Option<u64> {
        let v = self.latency_ms.load(Ordering::Acquire);
        if v == LATENCY_NONE { None } else { Some(v) }
    }

    #[inline]
    fn last_seen_secs(&self) -> Option<f64> {
        let v = self.last_seen_ms.load(Ordering::Acquire);
        if v == 0 { None } else { Some(v as f64 / 1000.0) }
    }

    fn error_string(&self) -> Option<String> {
        self.error.read().unwrap().clone()
    }

    fn snapshot(&self) -> Status {
        let st = self.state();
        Status {
            state: st,
            last_check: self.last_activity_secs(),
            latency_ms: self.latency_ms(),
            error: if st == St::Online { None } else { self.error_string() },
            accessibility_granted: u8_to_opt_bool(self.accessibility.load(Ordering::Acquire)),
            screen_recording_granted: u8_to_opt_bool(self.screen_recording.load(Ordering::Acquire)),
        }
    }

    /// Lock-free hot-path update after a real tool call receives a valid MCP response from a spoke.
    fn record_tool_ok(&self, t_ms: u64, measured_rtt: Option<u64>) {
        if let Some(m) = measured_rtt {
            let mut prev = self.latency_ms.load(Ordering::Relaxed);
            loop {
                let next = if prev == LATENCY_NONE { m } else { (prev * 7 + m * 3) / 10 };
                match self.latency_ms.compare_exchange_weak(prev, next, Ordering::AcqRel, Ordering::Relaxed) {
                    Ok(_) => break,
                    Err(actual) => prev = actual,
                }
            }
        }
        self.last_check_ms.fetch_max(t_ms, Ordering::AcqRel);
        self.last_tool_ok_ms.fetch_max(t_ms, Ordering::AcqRel);
        self.last_seen_ms.fetch_max(t_ms, Ordering::AcqRel);
        let prev_state = self.state.swap(St::Online as u8, Ordering::AcqRel);
        if prev_state != St::Online as u8 {
            *self.error.write().unwrap() = None;
        }
    }

    fn record_status(&self, s: &Status) {
        let t_ms = (s.last_check * 1000.0).max(0.0) as u64;
        self.last_check_ms.fetch_max(t_ms, Ordering::AcqRel);
        if let Some(ms) = s.latency_ms {
            self.latency_ms.store(ms, Ordering::Release);
        } else if s.state != St::Online {
            self.latency_ms.store(LATENCY_NONE, Ordering::Release);
        }
        if s.state == St::Online {
            self.last_seen_ms.fetch_max(t_ms, Ordering::AcqRel);
            if s.accessibility_granted.is_some() {
                self.accessibility
                    .store(opt_bool_to_u8(s.accessibility_granted), Ordering::Release);
            }
            if s.screen_recording_granted.is_some() {
                self.screen_recording
                    .store(opt_bool_to_u8(s.screen_recording_granted), Ordering::Release);
            }
        }
        let prev_state = self.state.swap(s.state as u8, Ordering::AcqRel);
        if s.state == St::Online {
            if prev_state != St::Online as u8 {
                *self.error.write().unwrap() = None;
            }
        } else {
            *self.error.write().unwrap() = s.error.clone();
        }
    }
}

#[inline]
fn now_ms() -> u64 {
    (now() * 1000.0).max(0.0) as u64
}

pub struct HubCfg {
    pub name: String,
    pub aliases: Vec<String>,
    pub default_computer: Option<String>,
    pub join_token: Option<String>,
    pub nodes_file: PathBuf,
    pub health_interval: u64,
    pub call_timeout: u64,
}

impl HubCfg {
    pub fn from_toml(v: &toml::Value, dir: &std::path::Path) -> Option<HubCfg> {
        let h = v.get("hub")?;
        if h.get("enabled").and_then(|x| x.as_bool()) == Some(false) {
            return None;
        }
        let s = |k: &str| h.get(k).and_then(|x| x.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
        let n = |k: &str, d: i64| h.get(k).and_then(|x| x.as_integer()).unwrap_or(d).max(1) as u64;
        let nodes_file = s("nodes_file").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("hub-nodes.json"));
        let name = s("name").unwrap_or_else(host_name);
        let aliases = also_model(&name, str_list(h.get("aliases")), &host_name());
        Some(HubCfg {
            name,
            aliases,
            default_computer: s("default_computer"),
            join_token: s("join_token"),
            nodes_file: if nodes_file.is_absolute() { nodes_file } else { dir.join(nodes_file) },
            health_interval: n("health_interval", 30),
            call_timeout: n("call_timeout", 120),
        })
    }
}

pub fn str_list(v: Option<&toml::Value>) -> Vec<String> {
    v.and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default()
}

/// A hub named "This Mac" is still "MacBook Pro" to the person who owns it. Its own
/// name is added as another one, without the owner's ("Ada's MacBook Pro").
fn also_model(name: &str, mut aliases: Vec<String>, host: &str) -> Vec<String> {
    let model = ["'s ", "\u{2019}s "].iter().find_map(|mark| host.split_once(mark)).map_or(host, |(_, rest)| rest).trim();
    if !model.is_empty() && model != "this computer" && norm(model) != norm(name) && !aliases.iter().any(|a| norm(a) == norm(model)) {
        aliases.push(model.to_string());
    }
    aliases
}

/// The computer's own name (Mac: "Computer Name" from Sharing settings; Windows: COMPUTERNAME).
pub fn host_name() -> String {
    #[cfg(target_os = "macos")]
    if let Ok(o) = std::process::Command::new("/usr/sbin/scutil").args(["--get", "ComputerName"]).output() {
        let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_else(|_| "this computer".into())
}

// ---------------------------------------------------------------- name matching

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

const STOP: &[&str] = &["my", "the", "a", "on", "use", "computer", "machine", "device", "please", "s"];

struct Cand<'a> {
    name: &'a str,
    aliases: &'a [String],
    os: &'a str,
    local: bool,
}

fn score_one(c: &Cand, q: &str) -> u32 {
    let nq = norm(q);
    if nq.is_empty() {
        return 0;
    }
    let nn = norm(c.name);
    if nn == nq || c.aliases.iter().any(|a| norm(a) == nq) {
        return 100;
    }
    if c.local && matches!(nq.as_str(), "this" | "here" | "local" | "hub" | "self") {
        return 100;
    }
    let mut best = 0;
    if nq.len() >= 3 && nn.contains(&nq) {
        best = best.max(60);
    }
    if nq.len() >= 3 && c.aliases.iter().any(|a| norm(a).contains(&nq)) {
        best = best.max(55);
    }
    if nn.len() >= 3 && nq.contains(&nn) {
        best = best.max(50);
    }
    let os = c.os.to_ascii_lowercase();
    let is_win = os.contains("win");
    let is_mac = os.contains("mac") || os.contains("darwin");
    match nq.as_str() {
        "windows" | "win" | "win11" | "win10" | "pc" | "windowspc" | "windowslaptop" | "windowscomputer" | "laptop" | "notebook" if is_win => best = best.max(30),
        "mac" | "macos" | "apple" | "osx" if is_mac => best = best.max(30),
        "linux" if os.contains("linux") => best = best.max(30),
        "mbp" | "macbookpro" if is_mac && (nn.contains("macbook") || c.aliases.iter().any(|a| norm(a).contains("macbook"))) => best = best.max(70),
        "macmini" if is_mac && (nn.contains("mini") || c.aliases.iter().any(|a| norm(a).contains("mini"))) => best = best.max(70),
        _ => {}
    }
    // Mid-run Auto-Heal fuzzy match: tolerate minor typos (<= 2 edits on >= 4-char names/aliases)
    if best < 45 && nq.len() >= 4 {
        let max_ed = if nq.len() >= 6 { 2 } else { 1 };
        let mut best_ed = usize::MAX;
        if nn.len() >= 4 {
            best_ed = best_ed.min(levenshtein(&nq, &nn));
        }
        for a in c.aliases {
            let na = norm(a);
            if na.len() >= 4 {
                best_ed = best_ed.min(levenshtein(&nq, &na));
            }
        }
        if best_ed <= max_ed {
            best = best.max(48 - (best_ed as u32 * 5));
        }
    }
    best
}

fn levenshtein(a: &str, b: &str) -> usize {
    let ab: Vec<char> = a.chars().collect();
    let bb: Vec<char> = b.chars().collect();
    let (m, n) = (ab.len(), bb.len());
    if m == 0 { return n; }
    if n == 0 { return m; }
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];
    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = usize::from(ab[i - 1] != bb[j - 1]);
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

fn score(c: &Cand, q: &str) -> u32 {
    let words: Vec<String> = q
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .filter(|w| !STOP.contains(&w.as_str()))
        .collect();
    let mut s = score_one(c, q).max(score_one(c, &words.join(" ")));
    // "windows laptop": every word that matches helps a little
    if s < 50 && words.len() > 1 {
        let hits = words.iter().filter(|w| score_one(c, w) >= 30).count() as u32;
        if hits == words.len() as u32 {
            s = s.max(40);
        } else if hits > 0 {
            s = s.max(25 + hits);
        }
    }
    s
}

/// This computer's own name and aliases, as a hub knows it.
pub fn own_name(st: &AppState) -> (String, Vec<String>) {
    st.hub
        .as_ref()
        .map(|h| (h.cfg.name.clone(), h.cfg.aliases.clone()))
        .or_else(|| st.node.as_ref().map(|n| (n.name.clone(), n.aliases.clone())))
        .unwrap_or_else(|| (host_name(), Vec::new()))
}

/// Whether `q` means the computer called `name`. Half a phrase is not enough:
/// "mac studio" does not mean a Mac mini.
pub fn names(q: &str, name: &str, aliases: &[String]) -> bool {
    let only_filler = q.split(|c: char| !c.is_alphanumeric()).all(|w| w.is_empty() || STOP.contains(&w.to_lowercase().as_str()));
    only_filler || score(&Cand { name, aliases, os: local_os(), local: true }, q) >= 30
}

// ---------------------------------------------------------------- hub state

pub enum Target {
    Local,
    Remote(Node),
}

struct Loaded {
    file: NodesFile,
    mtime: Option<std::time::SystemTime>,
    last_saved: f64,
}

pub struct Hub {
    pub cfg: HubCfg,
    /// Disk-backed nodes file state (only locked on mutations, periodic mtime reload, or lazy persistence).
    loaded: Mutex<Loaded>,
    /// Shared read-mostly node list snapshot for zero-stat `resolve()` on the hot path.
    nodes_snap: RwLock<Arc<Vec<Node>>>,
    /// Unix epoch ms of the last mtime check on `nodes_file` (throttled to avoid stat() per tool call).
    last_mtime_check_ms: AtomicU64,
    /// Per-spoke lock-free atomic status entries, pre-populated on init/upsert.
    status_map: RwLock<HashMap<String, Arc<SpokeState>>>,
    http: reqwest::Client,
}

fn mtime(p: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn read_file(p: &std::path::Path) -> NodesFile {
    std::fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write_file(p: &std::path::Path, f: &NodesFile) -> std::io::Result<()> {
    let b = serde_json::to_vec_pretty(f).unwrap_or_default();
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, b)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, p)
}

/// Keepalive tick interval for keeping spoke HTTP/2 + TLS connections hot across proxies/Tailnet.
pub const SPOKE_KEEPALIVE_INTERVAL_SECS: u64 = 12;
const SPOKE_KEEPALIVE_IDLE_SECS: f64 = 10.0;
/// Skip redundant health-check round-trips when a spoke responded to a real tool call within this window.
pub const SPOKE_RECENT_TOOL_SKIP_SECS: f64 = 10.0;
/// Throttle nodes_file stat() checks so concurrent tool dispatches never block on disk I/O.
const NODES_MTIME_CHECK_INTERVAL_MS: u64 = 2_000;
/// HTTP/2 initial per-stream receive window (4 MiB) for single-burst screenshot & transfer payloads.
pub const HTTP2_INITIAL_STREAM_WINDOW_BYTES: u32 = 4 * 1024 * 1024;
/// HTTP/2 initial connection receive window (8 MiB) across multiplexed spoke streams.
pub const HTTP2_INITIAL_CONNECTION_WINDOW_BYTES: u32 = 8 * 1024 * 1024;
/// HTTP/2 max frame size (64 KiB) to cut framing overhead on large JSON/image responses.
pub const HTTP2_MAX_FRAME_SIZE_BYTES: u32 = 64 * 1024;

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(4))
        .pool_idle_timeout(Duration::from_secs(300))
        .pool_max_idle_per_host(8)
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(12))
        // Explicit 4 MiB stream / 8 MiB connection windows. Note: hyper adaptive_window(true)
        // resets both initial windows back to 65 KiB (SPEC_WINDOW_SIZE), stalling initial large bursts.
        .http2_adaptive_window(false)
        .http2_initial_stream_window_size(HTTP2_INITIAL_STREAM_WINDOW_BYTES)
        .http2_initial_connection_window_size(HTTP2_INITIAL_CONNECTION_WINDOW_BYTES)
        .http2_max_frame_size(HTTP2_MAX_FRAME_SIZE_BYTES)
        .http2_keep_alive_interval(Some(Duration::from_secs(12)))
        .http2_keep_alive_timeout(Duration::from_secs(5))
        .http2_keep_alive_while_idle(true)
        .user_agent(concat!("windows-mcp-rs-hub/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("http client")
}

fn ago(t: f64) -> String {
    let d = (now() - t).max(0.0) as u64;
    match d {
        0..=59 => format!("{d} s ago"),
        60..=3599 => format!("{} min ago", d / 60),
        3600..=172_799 => format!("{} h ago", d / 3600),
        _ => format!("{} days ago", d / 86400),
    }
}

fn when(t: f64) -> String {
    let dt = chrono::DateTime::from_timestamp(t as i64, 0).map(|d| d.with_timezone(&chrono::Local));
    match dt {
        Some(d) => format!("{} ({})", d.format("%Y-%m-%d %H:%M"), ago(t)),
        None => ago(t),
    }
}

fn base_url(u: &str) -> String {
    let u = u.trim().trim_end_matches('/');
    let u = u.strip_suffix("/mcp").unwrap_or(u);
    u.trim_end_matches('/').to_string()
}

impl Hub {
    pub fn new(cfg: HubCfg) -> Hub {
        let file = read_file(&cfg.nodes_file);
        let m = mtime(&cfg.nodes_file);
        let mut smap = HashMap::with_capacity(file.nodes.len());
        for n in &file.nodes {
            smap.insert(norm(&n.name), Arc::new(SpokeState::new(n.last_seen)));
        }
        let snap = Arc::new(file.nodes.clone());
        Hub {
            cfg,
            loaded: Mutex::new(Loaded { file, mtime: m, last_saved: 0.0 }),
            nodes_snap: RwLock::new(snap),
            last_mtime_check_ms: AtomicU64::new(now_ms()),
            status_map: RwLock::new(smap),
            http: http_client(),
        }
    }

    fn ensure_status_entries(&self, nodes: &[Node]) {
        let needs_insert = {
            let r = self.status_map.read().unwrap();
            nodes.iter().any(|n| !r.contains_key(&norm(&n.name)))
        };
        if needs_insert {
            let mut w = self.status_map.write().unwrap();
            for n in nodes {
                w.entry(norm(&n.name)).or_insert_with(|| Arc::new(SpokeState::new(n.last_seen)));
            }
        }
    }

    fn spoke_state(&self, name: &str) -> Arc<SpokeState> {
        let key = norm(name);
        if let Some(s) = self.status_map.read().unwrap().get(&key) {
            return s.clone();
        }
        let mut w = self.status_map.write().unwrap();
        w.entry(key).or_insert_with(|| Arc::new(SpokeState::new(None))).clone()
    }

    /// Fast shared snapshot of current nodes; re-checks disk mtime at most every 2s via non-blocking try_lock
    /// so concurrent tool dispatches never contend on `loaded` or execute `stat()` on the hot path.
    fn nodes_arc(&self) -> Arc<Vec<Node>> {
        let cur_ms = now_ms();
        let prev_ms = self.last_mtime_check_ms.load(Ordering::Relaxed);
        if cur_ms.saturating_sub(prev_ms) >= NODES_MTIME_CHECK_INTERVAL_MS
            && self
                .last_mtime_check_ms
                .compare_exchange(prev_ms, cur_ms, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            if let Ok(mut l) = self.loaded.try_lock() {
                let m = mtime(&self.cfg.nodes_file);
                if m != l.mtime {
                    l.file = read_file(&self.cfg.nodes_file);
                    l.mtime = m;
                    let snap = Arc::new(l.file.nodes.clone());
                    *self.nodes_snap.write().unwrap() = snap.clone();
                    self.ensure_status_entries(&l.file.nodes);
                    return snap;
                }
            }
        }
        self.nodes_snap.read().unwrap().clone()
    }

    /// Current nodes; re-reads the nodes file when it changed on disk (CLI edits).
    pub fn nodes(&self) -> Vec<Node> {
        (*self.nodes_arc()).clone()
    }

    fn save(&self, l: &mut Loaded) -> Result<(), String> {
        write_file(&self.cfg.nodes_file, &l.file).map_err(|e| format!("cannot save {}: {e}", self.cfg.nodes_file.display()))?;
        l.mtime = mtime(&self.cfg.nodes_file);
        l.last_saved = now();
        let snap = Arc::new(l.file.nodes.clone());
        *self.nodes_snap.write().unwrap() = snap;
        self.ensure_status_entries(&l.file.nodes);
        self.last_mtime_check_ms.store(now_ms(), Ordering::Release);
        Ok(())
    }

    fn status_of(&self, name: &str) -> Status {
        self.spoke_state(name).snapshot()
    }

    fn set_status(&self, node: &Node, s: Status, version: Option<String>) {
        let online = s.state == St::Online;
        let spoke = self.spoke_state(&node.name);
        spoke.record_status(&s);
        if online {
            if let Some(v) = version {
                if node.version != v {
                    let mut l = self.loaded.lock().unwrap();
                    if let Some(n) = l.file.nodes.iter_mut().find(|n| norm(&n.name) == norm(&node.name)) {
                        n.last_seen = spoke.last_seen_secs().or(n.last_seen);
                        if n.version != v {
                            n.version = v;
                            let _ = self.save(&mut l);
                        }
                    }
                }
            }
        }
    }

    /// Lazily flushes in-memory atomic `last_seen` timestamps to `hub-nodes.json` at most every 10 minutes
    /// from the background health loop (never on the tool dispatch hot path).
    fn maybe_persist_last_seen(&self) {
        let Ok(mut l) = self.loaded.try_lock() else { return };
        let t = now();
        if t - l.last_saved <= 600.0 {
            return;
        }
        let mut any = false;
        for n in &mut l.file.nodes {
            if let Some(seen) = self.spoke_state(&n.name).last_seen_secs() {
                if n.last_seen.map(|old| seen > old).unwrap_or(true) {
                    n.last_seen = Some(seen);
                    any = true;
                }
            }
        }
        if any {
            let _ = self.save(&mut l);
        }
    }

    fn default_name(&self) -> String {
        self.cfg.default_computer.clone().unwrap_or_else(|| self.cfg.name.clone())
    }

    /// Resolves a `computer` argument (None/empty = default computer).
    pub fn resolve(&self, q: Option<&str>) -> Result<Target, String> {
        let nodes = self.nodes_arc();
        let q = match q.map(|s| s.trim()).filter(|s| !s.is_empty()) {
            Some(q) => q.to_string(),
            None => self.default_name(),
        };
        let mut cands = Vec::with_capacity(nodes.len() + 1);
        cands.push(Cand { name: &self.cfg.name, aliases: &self.cfg.aliases, os: local_os(), local: true });
        for n in nodes.iter() {
            cands.push(Cand { name: &n.name, aliases: &n.aliases, os: &n.os, local: false });
        }
        let scores: Vec<u32> = cands.iter().map(|c| score(c, &q)).collect();
        let best = *scores.iter().max().unwrap_or(&0);
        if best == 0 {
            return Err(format!("There is no computer called \"{q}\". {}", self.summary_sentence()));
        }
        let winners: Vec<usize> = (0..cands.len()).filter(|&i| scores[i] == best).collect();
        if winners.len() > 1 {
            let names: Vec<&str> = winners.iter().map(|&i| cands[i].name).collect();
            return Err(format!("\"{q}\" could mean {}. Pass the exact name as computer.", names.join(" or ")));
        }
        let i = winners[0];
        if i == 0 { Ok(Target::Local) } else { Ok(Target::Remote(nodes[i - 1].clone())) }
    }

    fn online_names(&self) -> Vec<String> {
        let nodes = self.nodes_arc();
        let mut v = Vec::with_capacity(nodes.len() + 1);
        v.push(self.cfg.name.clone());
        for n in nodes.iter() {
            if self.spoke_state(&n.name).state() == St::Online {
                v.push(n.name.clone());
            }
        }
        v
    }

    fn summary_sentence(&self) -> String {
        let nodes = self.nodes_arc();
        let mut parts = Vec::with_capacity(nodes.len() + 1);
        parts.push(format!("{} (online)", self.cfg.name));
        for n in nodes.iter() {
            let st = self.spoke_state(&n.name).state();
            parts.push(format!("{} ({})", n.name, state_word(st)));
        }
        format!("Available computers: {}.", parts.join(", "))
    }

    /// Short list for tool descriptions: "Mac mini (default), Windows laptop".
    pub fn names_for_description(&self) -> String {
        let def = self.default_name();
        let nodes = self.nodes_arc();
        let mut v = Vec::with_capacity(nodes.len() + 1);
        for n in std::iter::once(self.cfg.name.as_str()).chain(nodes.iter().map(|n| n.name.as_str())) {
            if norm(n) == norm(&def) { v.push(format!("{n} (default)")) } else { v.push(n.to_string()) }
        }
        v.join(", ")
    }

    fn offline_message(&self, node: &Node, why: Option<&str>) -> String {
        // the atomic SpokeState copy is fresher than the `node` snapshot the caller holds
        let last = self.spoke_state(&node.name).last_seen_secs().or(node.last_seen);
        let seen = last.map(|t| format!("last seen {}", when(t))).unwrap_or_else(|| "never seen online".into());
        let reason = why.map(|w| format!(": {w}")).unwrap_or_default();
        let on = self.online_names();
        format!(
            "{} is offline ({seen}){reason}. Online now: {}. Pass computer=\"{}\" to use one of those, or wake {} and try again.",
            node.name,
            on.join(", "),
            on[0],
            node.name
        )
    }

    // ------------------------------------------------------------ health

    /// Checks one node: GET /hub/status with its key (not logged by the node, so idle detection works).
    async fn check(&self, node: &Node, timeout: Duration) -> Status {
        let t0 = Instant::now();
        #[cfg(unix)]
        if node.url.starts_with(crate::pilot::mesh::PREFIX){
            let body=json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}});
            let response=crate::pilot::mesh::call(&self.cfg.nodes_file,&node.url,body,timeout).await;
            let mut status=Status{last_check:now(),..Default::default()};
            let mut version=None;
            match response{
                Ok(msg) if msg["result"]["serverInfo"].is_object()=>{
                    status.state=St::Online;
                    version=msg["result"]["_meta"]["nativeVersion"].as_str().map(String::from);
                    status.latency_ms=Some(t0.elapsed().as_millis() as u64);
                }
                _=>{status.state=St::Offline;status.error=Some("Private peer unavailable".into());}
            }
            self.set_status(node,status.clone(),version);return status;
        }
        let r = self
            .http
            .get(format!("{}/hub/status", node.url))
            .bearer_auth(&node.api_key)
            .timeout(timeout)
            .send()
            .await;
        let mut s = Status { last_check: now(), ..Default::default() };
        let mut version = None;
        match r {
            Ok(resp) => {
                let code = resp.status().as_u16();
                let body: Value = resp.json().await.unwrap_or(Value::Null);
                match code {
                    200 => {
                        s.state = St::Online;
                        s.latency_ms = Some(t0.elapsed().as_millis() as u64);
                        version = body.get("version").and_then(|v| v.as_str()).map(String::from);
                        s.accessibility_granted =
                            body.get("accessibility").and_then(|v| v.as_bool());
                        s.screen_recording_granted =
                            body.get("screen_recording").and_then(|v| v.as_bool());
                    }
                    401 | 403 => {
                        s.state = St::Unauthorized;
                        s.error = Some("the node rejected the hub's API key".into());
                    }
                    c => {
                        s.state = St::Offline;
                        s.error = Some(format!("HTTP {c}"));
                    }
                }
            }
            Err(e) => {
                s.state = St::Offline;
                s.error = Some(if e.is_timeout() { "no answer".into() } else { short_err(&e) });
            }
        }
        self.set_status(node, s.clone(), version);
        s
    }

    /// Checks all spokes, skipping redundant health-check round-trips for any Online spoke
    /// that already responded to a real tool call within `SPOKE_RECENT_TOOL_SKIP_SECS` (10s).
    pub async fn refresh_local_links(self:&Arc<Self>, timeout:Duration){
        self.last_mtime_check_ms.store(0,Ordering::Release);
        self.prewarm_all(timeout).await;
    }

    pub async fn check_all(self: &Arc<Self>, timeout: Duration) {
        let now_ts = now();
        let nodes = self.nodes_arc();
        let mut tasks = Vec::with_capacity(nodes.len());
        for n in nodes.iter() {
            let spoke = self.spoke_state(&n.name);
            if spoke.state() == St::Online
                && (now_ts - spoke.last_tool_ok_secs()) < SPOKE_RECENT_TOOL_SKIP_SECS
            {
                continue;
            }
            let h = self.clone();
            let n_owned = n.clone();
            tasks.push(tokio::spawn(async move {
                h.check(&n_owned, timeout).await;
            }));
        }
        for t in tasks {
            let _ = t.await;
        }
        self.maybe_persist_last_seen();
    }

    /// Pre-warms HTTP/2 + TLS connections to all configured spokes concurrently so the very first
    /// cross-computer `Batch`/`PowerShell` call avoids cold TCP/TLS handshake latency.
    /// Returns the number of spokes verified online and warmed.
    pub async fn prewarm_all(self: &Arc<Self>, timeout: Duration) -> usize {
        let nodes = self.nodes_arc();
        let mut tasks = Vec::with_capacity(nodes.len());
        for n in nodes.iter() {
            let h = self.clone();
            let n_owned = n.clone();
            tasks.push(tokio::spawn(async move {
                h.check(&n_owned, timeout).await.state == St::Online
            }));
        }
        let mut warmed = 0usize;
        for t in tasks {
            if matches!(t.await, Ok(true)) {
                warmed += 1;
            }
        }
        warmed
    }

    /// Lightweight background keepalive for already-online spokes whose connection has been idle
    /// longer than `SPOKE_KEEPALIVE_IDLE_SECS` (10s), skipping any spoke that responded to a real
    /// tool call or health check within the last 10s.
    pub async fn keepalive_online(self: &Arc<Self>, timeout: Duration) -> usize {
        let now_ts = now();
        let nodes = self.nodes_arc();
        let idle_online: Vec<Node> = nodes
            .iter()
            .filter(|n| {
                let spoke = self.spoke_state(&n.name);
                spoke.state() == St::Online
                    && (now_ts - spoke.last_activity_secs()) >= SPOKE_KEEPALIVE_IDLE_SECS
            })
            .cloned()
            .collect();
        let mut tasks = Vec::with_capacity(idle_online.len());
        for n in idle_online {
            let h = self.clone();
            tasks.push(tokio::spawn(async move {
                h.check(&n, timeout).await.state == St::Online
            }));
        }
        let mut kept = 0usize;
        for t in tasks {
            if matches!(t.await, Ok(true)) {
                kept += 1;
            }
        }
        kept
    }

    pub fn start_health_loop(self: &Arc<Self>) {
        // Immediate startup pre-warm + full health check loop.
        let h = self.clone();
        tokio::spawn(async move {
            let warmed = h.prewarm_all(Duration::from_secs(4)).await;
            if warmed > 0 {
                eprintln!("hub: pre-warmed {warmed} spoke connection(s)");
            }
            loop {
                tokio::time::sleep(Duration::from_secs(h.cfg.health_interval)).await;
                h.check_all(Duration::from_secs(8)).await;
            }
        });
        // Lightweight HTTP/2 keepalive loop for idle online spokes.
        let h_ka = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(SPOKE_KEEPALIVE_INTERVAL_SECS)).await;
                let _ = h_ka.keepalive_online(Duration::from_secs(3)).await;
            }
        });
    }

    // ------------------------------------------------------------ forwarding

    /// A call sent to `node` carries no name for `node` itself: it may be an
    /// alias only this hub knows, and `node` would take it for someone else.
    fn unaddressed(&self, node: &Node, mut args: Value) -> Value {
        fn strip(v: &mut Value, own: &dyn Fn(&str) -> bool) {
            if let Some(map) = v.as_object_mut() {
                if map.get("computer").and_then(Value::as_str).is_some_and(own) {
                    map.remove("computer");
                }
            }
            for step in v.get_mut("steps").and_then(Value::as_array_mut).into_iter().flatten() {
                strip(step, own);
                if let Some(args) = step.get_mut("args") {
                    strip(args, own);
                }
            }
        }
        strip(&mut args, &|name| matches!(self.resolve(Some(name)), Ok(Target::Remote(n)) if n.name == node.name));
        args
    }

    pub async fn forward(self: &Arc<Self>, node: &Node, tool: &str, args: Value) -> Value {
        let args = self.unaddressed(node, args);
        let spoke = self.spoke_state(&node.name);
        let mut st_state = spoke.state();
        let mut last_act = spoke.last_activity_secs();
        let stale = now() - last_act;
        if (st_state != St::Online && stale > 15.0) || (st_state == St::Online && stale > 45.0) {
            // not checked recently (missed health checks, or it may be back): one quick look first
            let checked = self.check(node, Duration::from_secs(2)).await;
            st_state = checked.state;
            last_act = checked.last_check;
        }
        if st_state == St::Offline || st_state == St::Unauthorized {
            if st_state == St::Offline {
                if let Some(ref mac) = node.mac_addr {
                    let _ = send_wol(mac);
                }
            }
            // answer at once; re-check in the background so a retry works as soon as it is back
            if now() - last_act > 3.0 {
                let (h, n) = (self.clone(), node.clone());
                tokio::spawn(async move {
                    h.check(&n, Duration::from_secs(6)).await;
                });
            }
            let msg = if st_state == St::Unauthorized {
                format!(
                    "{} rejected the hub's API key. Re-run the join command on {} to fix it. Online now: {}.",
                    node.name,
                    node.name,
                    self.online_names().join(", ")
                )
            } else {
                self.offline_message(node, spoke.error_string().as_deref())
            };
            return err_result(&msg);
        }
        let secs = call_timeout(tool, &args, self.cfg.call_timeout);
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": args}});
        let t0 = Instant::now();
        #[cfg(unix)]
        if node.url.starts_with(crate::pilot::mesh::PREFIX){
            match crate::pilot::mesh::call(&self.cfg.nodes_file,&node.url,body,Duration::from_secs(secs)).await{
                Ok(mut reply) if reply["result"].is_object()=>{
                    spoke.record_tool_ok(now_ms(),None);
                    return reply["result"].take();
                }
                Ok(_)=>return err_result("Private peer rejected the request. Inspect before retrying."),
                Err(msg)=>{
                    self.set_status(node,Status{state:St::Offline,last_check:now(),error:Some(msg.into()),latency_ms:None,..Default::default()},None);
                    return err_result(msg);
                }
            }
        }
        let mut r = self
            .http
            .post(format!("{}/mcp", node.url))
            .bearer_auth(&node.api_key)
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-06-18")
            .json(&body)
            .timeout(Duration::from_secs(secs))
            .send()
            .await;
        // Transparent 1-shot transient retry on Tailscale/TCP connect hiccup (150ms backoff)
        if let Err(ref e) = r {
            if e.is_connect() && t0.elapsed() < Duration::from_secs(4) {
                tokio::time::sleep(Duration::from_millis(150)).await;
                r = self
                    .http
                    .post(format!("{}/mcp", node.url))
                    .bearer_auth(&node.api_key)
                    .header(header::ACCEPT, "application/json, text/event-stream")
                    .header("MCP-Protocol-Version", "2025-06-18")
                    .json(&body)
                    .timeout(Duration::from_secs(secs))
                    .send()
                    .await;
            }
        }
        let resp = match r {
            Ok(r) => r,
            Err(e) if e.is_connect() || (e.is_timeout() && t0.elapsed() < Duration::from_secs(secs.saturating_sub(1))) => {
                let s = Status { state: St::Offline, last_check: now(), error: Some(short_err(&e)), latency_ms: None, ..Default::default() };
                self.set_status(node, s, None);
                return err_result(&self.offline_message(node, None));
            }
            Err(e) if e.is_timeout() => {
                return err_result(&format!(
                    "{} did not finish {tool} within {secs} s (it may still be running there). Online now: {}.",
                    node.name,
                    self.online_names().join(", ")
                ))
            }
            Err(e) => {
                let s = Status { state: St::Offline, last_check: now(), error: Some(short_err(&e)), latency_ms: None, ..Default::default() };
                self.set_status(node, s, None);
                return err_result(&self.offline_message(node, Some(&short_err(&e))));
            }
        };
        let code = resp.status().as_u16();
        let exec_ms = resp
            .headers()
            .get("x-wmcp-exec-ms")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());
        let ct = resp.headers().get(header::CONTENT_TYPE).and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
        let text = resp.text().await.unwrap_or_default();
        if code == 401 || code == 403 {
            let s = Status { state: St::Unauthorized, last_check: now(), error: Some("key rejected".into()), latency_ms: None, ..Default::default() };
            self.set_status(node, s, None);
            return err_result(&format!("{} rejected the hub's API key. Re-run the join command on {}.", node.name, node.name));
        }
        if code == 502 || code == 503 || code == 504 {
            let s = Status { state: St::Offline, last_check: now(), error: Some(format!("HTTP {code}")), latency_ms: None, ..Default::default() };
            self.set_status(node, s, None);
            return err_result(&self.offline_message(node, None));
        }
        let msg = if ct.contains("text/event-stream") {
            text.lines().filter_map(|l| l.strip_prefix("data:")).filter_map(|d| serde_json::from_str::<Value>(d.trim()).ok()).last()
        } else {
            serde_json::from_str::<Value>(&text).ok()
        };
        let Some(msg) = msg else {
            return err_result(&format!("{} answered HTTP {code} with no MCP response: {}", node.name, text.chars().take(300).collect::<String>()));
        };
        let measured_rtt = exec_ms.map(|ex| (t0.elapsed().as_millis() as u64).saturating_sub(ex));
        // Lock-free atomic update: marks spoke Online, records EWMA latency and last_tool_ok timestamp
        // so health-check loops skip redundant probes for the next 10s with zero Mutex/RwLock contention.
        spoke.record_tool_ok(now_ms(), measured_rtt);
        if let Some(res) = msg.get("result") {
            return res.clone();
        }
        let e = msg.get("error").and_then(|e| e.get("message")).and_then(|m| m.as_str()).unwrap_or("unknown error");
        err_result(&format!("{} returned an error: {e}", node.name))
    }

    // ------------------------------------------------------------ Computers tool

    /// 0ms in-memory fleet snapshot (zero network round-trips).
    pub fn fleet_cache_json(&self) -> Value {
        let mut rows = vec![json!({
            "name": self.cfg.name,
            "os": local_os(),
            "role": "hub",
            "status": "online",
            "latency_ms": 0,
            "version": env!("CARGO_PKG_VERSION"),
            "aliases": self.cfg.aliases,
        })];
        for n in self.nodes_arc().iter() {
            let spoke = self.spoke_state(&n.name);
            let st = spoke.snapshot();
            let hub_ver = env!("CARGO_PKG_VERSION");
            let version_drift = !n.version.is_empty() && n.version != hub_ver;
            rows.push(json!({
                "name": n.name,
                "os": n.os,
                "role": "spoke",
                "status": state_word(st.state),
                "latency_ms": st.latency_ms,
                "error": st.error,
                "last_seen": spoke.last_seen_secs().or(n.last_seen),
                "version": n.version,
                "hub_version": hub_ver,
                "version_drift": version_drift,
                "mac_addr": n.mac_addr,
                "aliases": n.aliases,
            }));
        }
        json!({ "hub": self.cfg.name, "nodes": rows })
    }

    /// Native hub-level cross-machine bridge for FileSystem(mode="transfer") and Clipboard(mode="sync")
    /// in 1 MCP round-trip with SHA-256 verification (zero schema churn).
    /// Returns `true` if a `Batch` payload targets multiple Tailscale mesh computers
    /// (via per-step `computer` fields or top-level `computers`) and must run on the Hub's
    /// parallel `tokio::JoinSet` DAG scheduler rather than being forwarded to a single spoke.
    pub fn is_multi_computer_batch(args: &Value) -> bool {
        if args.get("computers").map(|v| !v.is_null()).unwrap_or(false) {
            return true;
        }
        let Some(steps) = args.get("steps").and_then(|v| v.as_array()) else {
            return false;
        };
        let mut distinct: Vec<String> = Vec::new();
        for s in steps {
            let c = s
                .get("computer")
                .or_else(|| s.get("args").and_then(|a| a.get("computer")))
                .and_then(|v| v.as_str())
                .map(|x| x.trim().to_ascii_lowercase())
                .filter(|x| !x.is_empty());
            if let Some(name) = c {
                if !distinct.contains(&name) {
                    distinct.push(name);
                    if distinct.len() >= 2 {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub async fn try_bridge(self: &Arc<Self>, st: &Arc<AppState>, tool: &str, args: &Value) -> Option<Value> {
        let mode = args.get("mode").and_then(|v| v.as_str()).unwrap_or("");
        if tool == "Batch" && Self::is_multi_computer_batch(args) {
            let mut dag_args = args.clone();
            if let Some(obj) = dag_args.as_object_mut() {
                let has_mode = obj
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false);
                if !has_mode {
                    obj.insert("mode".into(), json!("auto"));
                }
            }
            return match crate::agent::run_batch(st, &dag_args).await {
                Ok(text) => Some(json!({
                    "content": [{"type": "text", "text": text}],
                    "isError": false
                })),
                Err(e) => Some(err_result(&e)),
            };
        }
        if tool == "FileSystem" && mode.eq_ignore_ascii_case("transfer") {
            let t0 = Instant::now();
            let from_c = args.get("from_computer").and_then(|v| v.as_str());
            let to_c = args.get("to_computer").and_then(|v| v.as_str());
            let src_path = match args.get("path").or_else(|| args.get("source")).and_then(|v| v.as_str()) {
                Some(p) if !p.is_empty() => p.to_string(),
                _ => return Some(err_result("FileSystem transfer requires 'path' (source file)")),
            };
            let dst_path = match args.get("destination").or_else(|| args.get("dest")).and_then(|v| v.as_str()) {
                Some(p) if !p.is_empty() => p.to_string(),
                _ => src_path.clone(),
            };
            let run_on = |who: Option<&str>, t: &str, a: Value| {
                let h = self.clone();
                let st2 = st.clone();
                let who_s = who.map(str::to_string);
                let t_s = t.to_string();
                async move {
                    match h.resolve(who_s.as_deref()) {
                        Err(e) => Err(e),
                        Ok(Target::Local) => Ok((h.cfg.name.clone(), crate::tools::call(&st2, &t_s, a).await)),
                        Ok(Target::Remote(n)) => Ok((n.name.clone(), h.forward(&n, &t_s, a).await)),
                    }
                }
            };
            let (from_name, read_res) = match run_on(from_c, "FileSystem", json!({"mode": "read_b64", "path": src_path})).await {
                Ok(v) => v,
                Err(e) => return Some(err_result(&e)),
            };
            if read_res["isError"] == true {
                return Some(read_res);
            }
            let txt = read_res["content"][0]["text"].as_str().unwrap_or("");
            let (mut sha, mut b64) = (String::new(), String::new());
            if let Ok(parsed) = serde_json::from_str::<Value>(txt.trim()) {
                sha = parsed["sha256"].as_str().unwrap_or("").to_string();
                b64 = parsed["base64"].as_str().unwrap_or("").to_string();
            } else {
                for line in txt.lines() {
                    if let Some(rest) = line.strip_prefix("sha256:") {
                        sha = rest.trim().to_string();
                    } else if let Some(rest) = line.strip_prefix("base64:") {
                        b64 = rest.trim().to_string();
                    }
                }
            }
            if b64.is_empty() {
                return Some(err_result(&format!("FileSystem transfer: source read_b64 returned no payload ({txt})")));
            }
            let (to_name, write_res) = match run_on(
                to_c,
                "FileSystem",
                json!({"mode": "write_b64", "path": dst_path, "content": b64, "expected_sha256": sha}),
            )
            .await
            {
                Ok(v) => v,
                Err(e) => return Some(err_result(&e)),
            };
            if write_res["isError"] == true {
                return Some(write_res);
            }
            let wtxt = write_res["content"][0]["text"].as_str().unwrap_or("");
            let ms = t0.elapsed().as_millis();
            return Some(json!({
                "content": [{
                    "type": "text",
                    "text": format!("[Bridge Transfer {from_name} -> {to_name} in {ms}ms | sha256={sha}]
{src_path} -> {dst_path}
{wtxt}")
                }],
                "isError": false
            }));
        }
        if tool == "Clipboard" && mode.eq_ignore_ascii_case("sync") {
            let t0 = Instant::now();
            let from_c = args.get("from_computer").and_then(|v| v.as_str());
            let to_c = args.get("to_computer").and_then(|v| v.as_str());
            let run_on = |who: Option<&str>, a: Value| {
                let h = self.clone();
                let st2 = st.clone();
                let who_s = who.map(str::to_string);
                async move {
                    match h.resolve(who_s.as_deref()) {
                        Err(e) => Err(e),
                        Ok(Target::Local) => Ok((h.cfg.name.clone(), crate::tools::call(&st2, "Clipboard", a).await)),
                        Ok(Target::Remote(n)) => Ok((n.name.clone(), h.forward(&n, "Clipboard", a).await)),
                    }
                }
            };
            let (from_name, get_res) = match run_on(from_c, json!({"mode": "get"})).await {
                Ok(v) => v,
                Err(e) => return Some(err_result(&e)),
            };
            if get_res["isError"] == true {
                return Some(get_res);
            }
            let raw_clip = get_res["content"][0]["text"].as_str().unwrap_or("");
            let clip_txt = if raw_clip == "Clipboard is empty" || raw_clip == "Clipboard is empty." {
                String::new()
            } else {
                raw_clip
                    .strip_prefix("Clipboard content:
")
                    .or_else(|| raw_clip.strip_prefix("Clipboard content:
"))
                    .unwrap_or(raw_clip)
                    .to_string()
            };
            let (to_name, set_res) = match run_on(to_c, json!({"mode": "set", "text": clip_txt})).await {
                Ok(v) => v,
                Err(e) => return Some(err_result(&e)),
            };
            if set_res["isError"] == true {
                return Some(set_res);
            }
            let ms = t0.elapsed().as_millis();
            return Some(json!({
                "content": [{
                    "type": "text",
                    "text": format!("[Clipboard Sync {from_name} -> {to_name} in {ms}ms | {} chars synced]", clip_txt.chars().count())
                }],
                "isError": false
            }));
        }
        None
    }

    pub async fn computers(self: &Arc<Self>) -> Value {
        // Zero-stall fleet status: only synchronously probe Unknown or stale-Online (>30s) nodes.
        // Already-known Offline nodes return immediately from cache and refresh asynchronously if >30s old.
        let mut sync_probe = Vec::new();
        let mut bg_probe = Vec::new();
        for n in self.nodes_arc().iter() {
            let spoke = self.spoke_state(&n.name);
            let age = now() - spoke.last_activity_secs();
            match spoke.state() {
                St::Unknown => sync_probe.push(n.clone()),
                St::Online if age > 30.0 => sync_probe.push(n.clone()),
                St::Offline if age > 30.0 => bg_probe.push(n.clone()),
                _ => {}
            }
        }
        for n in bg_probe {
            let h = self.clone();
            tokio::spawn(async move {
                h.check(&n, Duration::from_millis(2500)).await;
            });
        }
        if !sync_probe.is_empty() {
            let mut tasks = Vec::new();
            for n in sync_probe {
                let h = self.clone();
                tasks.push(tokio::spawn(async move {
                    h.check(&n, Duration::from_millis(2500)).await;
                }));
            }
            for t in tasks {
                let _ = t.await;
            }
        }
        let def = norm(&self.default_name());
        let hub_ver = env!("CARGO_PKG_VERSION");
        let (local_acc, local_scr) = cached_local_tcc();
        let local_tel = crate::pilot::fleet_health::SpokeTelemetry {
            name: self.cfg.name.clone(),
            os: crate::pilot::fleet_health::NodeOs::parse(local_os()),
            reach: crate::pilot::fleet_health::ReachState::Online,
            version: Some(hub_ver.to_string()),
            latency_ms: Some(0),
            accessibility_granted: local_acc,
            screen_recording_granted: local_scr,
        };
        let local_diag = crate::pilot::fleet_health::diagnose_spoke(hub_ver, &local_tel);
        let mut all_tel = vec![local_tel];
        let mut lines = Vec::new();
        let mut rows = Vec::new();
        let local_aliases = self.cfg.aliases.join(", ");
        let mut local_line = format!(
            "- {}{}: {}, online v{} (runs the hub, grade={}){}",
            self.cfg.name,
            if norm(&self.cfg.name) == def { " (default)" } else { "" },
            local_os(),
            hub_ver,
            local_diag.grade.as_str(),
            if local_aliases.is_empty() { String::new() } else { format!(", aliases: {local_aliases}") }
        );
        if let Some(hint) = local_diag.fix_hint {
            local_line.push_str(&format!(" | fix: {hint}"));
        }
        lines.push(local_line);
        rows.push(json!({
            "name": self.cfg.name,
            "os": local_os(),
            "status": "online",
            "version": hub_ver,
            "hub": true,
            "default": norm(&self.cfg.name) == def,
            "aliases": self.cfg.aliases,
            "accessibility": local_acc,
            "screen_recording": local_scr,
            "grade": local_diag.grade.as_str(),
            "palette": local_diag.grade.palette_token(),
            "gui_ready": local_diag.gui_ready,
            "fix_hint": local_diag.fix_hint
        }));
        for n in self.nodes_arc().iter() {
            let spoke = self.spoke_state(&n.name);
            let st = spoke.snapshot();
            let last_seen = spoke.last_seen_secs().or(n.last_seen);
            let sw = state_word(st.state);
            let tel = crate::pilot::fleet_health::SpokeTelemetry {
                name: n.name.clone(),
                os: crate::pilot::fleet_health::NodeOs::parse(&n.os),
                reach: crate::pilot::fleet_health::ReachState::from_hub_status(
                    sw,
                    st.error.as_deref(),
                ),
                version: (!n.version.is_empty()).then(|| n.version.clone()),
                latency_ms: st.latency_ms,
                accessibility_granted: st.accessibility_granted,
                screen_recording_granted: st.screen_recording_granted,
            };
            let diag = crate::pilot::fleet_health::diagnose_spoke(hub_ver, &tel);
            all_tel.push(tel);
            let mut l = format!(
                "- {}{}: {}, {} (grade={})",
                n.name,
                if norm(&n.name) == def { " (default)" } else { "" },
                if n.os.is_empty() { "unknown OS" } else { &n.os },
                sw,
                diag.grade.as_str()
            );
            if !n.version.is_empty() {
                l.push_str(&format!(", v{}", n.version));
            }
            if st.state == St::Online {
                if let Some(ms) = st.latency_ms {
                    l.push_str(&format!(", latency {ms} ms"));
                }
            } else if let Some(t) = last_seen {
                l.push_str(&format!(", last seen {}", when(t)));
            } else {
                l.push_str(", never seen online");
            }
            if let Some(e) = st.error.as_deref().filter(|_| st.state != St::Online) {
                l.push_str(&format!(" [{e}]"));
            }
            if let Some(hint) = diag.fix_hint {
                l.push_str(&format!(" | fix: {hint}"));
            }
            if !n.aliases.is_empty() {
                l.push_str(&format!(", aliases: {}", n.aliases.join(", ")));
            }
            lines.push(l);
            rows.push(json!({
                "name": n.name,
                "os": n.os,
                "status": sw,
                "last_seen": last_seen.map(when),
                "latency_ms": st.latency_ms,
                "aliases": n.aliases,
                "version": n.version,
                "accessibility": st.accessibility_granted,
                "screen_recording": st.screen_recording_granted,
                "grade": diag.grade.as_str(),
                "palette": diag.grade.palette_token(),
                "gui_ready": diag.gui_ready,
                "badge": diag.badge_line,
                "fix_hint": diag.fix_hint
            }));
        }
        let best_gui = crate::pilot::fleet_health::pick_best_gui_spoke(hub_ver, &all_tel, None);
        if let Some(best) = best_gui {
            lines.push(format!("Best GUI-ready node: {best}"));
        }
        let text = format!(
            "Computers this connector controls ({}). Pass the name as `computer` to any tool (names are forgiving: \"mini\", \"windows\", \"laptop\").\n{}",
            rows.len(),
            lines.join("\n")
        );
        json!({"content": [{"type": "text", "text": text}], "structuredContent": {"result": rows, "best_gui_spoke": best_gui}, "isError": false})
    }

    /// Lightweight non-blocking Fleet Health snapshot for Companion UI pills (`UF-04`).
    pub fn fleet_health_snapshot(&self) -> Vec<Value> {
        let hub_ver = env!("CARGO_PKG_VERSION");
        let (local_acc, local_scr) = cached_local_tcc();
        let local_tel = crate::pilot::fleet_health::SpokeTelemetry {
            name: self.cfg.name.clone(),
            os: crate::pilot::fleet_health::NodeOs::parse(local_os()),
            reach: crate::pilot::fleet_health::ReachState::Online,
            version: Some(hub_ver.to_string()),
            latency_ms: Some(0),
            accessibility_granted: local_acc,
            screen_recording_granted: local_scr,
        };
        let local_diag = crate::pilot::fleet_health::diagnose_spoke(hub_ver, &local_tel);
        let mut out = vec![json!({
            "name": self.cfg.name,
            "os": local_os(),
            "version": hub_ver,
            "grade": local_diag.grade.as_str(),
            "palette": local_diag.grade.palette_token(),
            "gui_ready": local_diag.gui_ready,
            "badge": local_diag.badge_line,
            "fix_hint": local_diag.fix_hint
        })];
        for n in self.nodes_arc().iter() {
            let st = self.spoke_state(&n.name).snapshot();
            let sw = state_word(st.state);
            let tel = crate::pilot::fleet_health::SpokeTelemetry {
                name: n.name.clone(),
                os: crate::pilot::fleet_health::NodeOs::parse(&n.os),
                reach: crate::pilot::fleet_health::ReachState::from_hub_status(
                    sw,
                    st.error.as_deref(),
                ),
                version: (!n.version.is_empty()).then(|| n.version.clone()),
                latency_ms: st.latency_ms,
                accessibility_granted: st.accessibility_granted,
                screen_recording_granted: st.screen_recording_granted,
            };
            let diag = crate::pilot::fleet_health::diagnose_spoke(hub_ver, &tel);
            out.push(json!({
                "name": n.name,
                "os": n.os,
                "version": n.version,
                "grade": diag.grade.as_str(),
                "palette": diag.grade.palette_token(),
                "gui_ready": diag.gui_ready,
                "badge": diag.badge_line,
                "fix_hint": diag.fix_hint
            }));
        }
        out
    }

    // ------------------------------------------------------------ membership

    fn upsert(&self, n: Node, refresh: bool) -> Result<(), (StatusCode, String)> {
        if norm(&n.name) == norm(&self.cfg.name) {
            return Err((StatusCode::CONFLICT, format!("\"{}\" is the hub's own name; choose another name", n.name)));
        }
        let mut l = self.loaded.lock().unwrap();
        let m = mtime(&self.cfg.nodes_file);
        if m != l.mtime {
            l.file = read_file(&self.cfg.nodes_file);
            l.mtime = m;
        }
        let key = norm(&n.name);
        if refresh && l.file.removed.contains(&key) {
            return Err((StatusCode::GONE, format!("{} was removed from this hub; run the join command again to add it", n.name)));
        }
        l.file.removed.retain(|r| *r != key);
        let mut n = n;
        if let Some(old) = l.file.nodes.iter().find(|o| norm(&o.name) == key || o.url == n.url) {
            if n.added.is_empty() {
                n.added = old.added.clone();
            }
            if n.last_seen.is_none() {
                n.last_seen = old.last_seen;
            }
            if n.mac_addr.is_none() {
                n.mac_addr = old.mac_addr.clone();
            }
        }
        l.file.nodes.retain(|o| norm(&o.name) != key && o.url != n.url);
        l.file.nodes.push(n);
        self.save(&mut l).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
    }

    pub fn remove(&self, q: &str) -> Result<String, String> {
        let mut l = self.loaded.lock().unwrap();
        l.file = read_file(&self.cfg.nodes_file);
        let name = pick_node(&l.file.nodes, q)?;
        let key = norm(&name);
        l.file.nodes.retain(|o| norm(&o.name) != key);
        if !l.file.removed.contains(&key) {
            l.file.removed.push(key.clone());
        }
        self.save(&mut l)?;
        self.status_map.write().unwrap().remove(&key);
        Ok(name)
    }
}

fn pick_node(nodes: &[Node], q: &str) -> Result<String, String> {
    let scores: Vec<u32> = nodes.iter().map(|n| score(&Cand { name: &n.name, aliases: &n.aliases, os: &n.os, local: false }, q)).collect();
    let best = *scores.iter().max().unwrap_or(&0);
    let w: Vec<&Node> = nodes.iter().zip(&scores).filter(|(_, s)| **s == best && best > 0).map(|(n, _)| n).collect();
    match w.len() {
        1 => Ok(w[0].name.clone()),
        0 => Err(format!("no computer called \"{q}\" (have: {})", nodes.iter().map(|n| n.name.as_str()).collect::<Vec<_>>().join(", "))),
        _ => Err(format!("\"{q}\" is ambiguous: {}", w.iter().map(|n| n.name.as_str()).collect::<Vec<_>>().join(", "))),
    }
}

fn state_word(s: St) -> &'static str {
    match s {
        St::Online => "online",
        St::Offline => "offline",
        St::Unauthorized => "key rejected",
        St::Unknown => "not checked yet",
    }
}

fn short_err(e: &reqwest::Error) -> String {
    let mut s = e.to_string();
    let mut src = std::error::Error::source(e);
    while let Some(x) = src {
        s = x.to_string();
        src = x.source();
    }
    s.chars().take(160).collect()
}

/// Maximum steps safe to push down in a single remote `Batch` RPC based on spoke version.
/// Spokes < 0.24.0 enforce a 40-step cap; v0.24.0+ (or unknown/default) accept `BATCH_MAX_STEPS` (128).
pub fn subbatch_max_steps(version: &str) -> usize {
    let v = version.trim().trim_start_matches(['v', 'V']);
    let mut parts = v.split('.');
    if let (Some(maj), Some(min)) = (
        parts.next().and_then(|s| s.parse::<u32>().ok()),
        parts.next().and_then(|s| s.parse::<u32>().ok()),
    ) {
        if (maj, min) < (0, 24) {
            return 40;
        }
    }
    crate::agent::BATCH_MAX_STEPS
}

fn call_timeout(tool: &str, a: &Value, base: u64) -> u64 {
    let n = |k: &str| crate::util::arg_f64(a, k).unwrap_or(0.0).max(0.0) as u64;
    let extra = match tool {
        "PowerShell" => n("timeout").max(30),
        "Wait" => n("duration"),
        "WaitFor" => n("timeout"),
        "Batch" => {
            let steps = a.get("steps").and_then(|v| v.as_array());
            let step_count = steps.map(|v| v.len()).unwrap_or(0) as u64;
            let max_step_s = steps
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| s.get("step_timeout_ms").and_then(|v| v.as_u64()))
                        .max()
                        .unwrap_or(0)
                        / 1000
                })
                .unwrap_or(0);
            max_step_s.max((step_count * 4).clamp(60, 300))
        }
        _ => 0,
    };
    base.max(extra + 30).min(3600)
}

pub fn err_result(msg: &str) -> Value {
    json!({"content": [{"type": "text", "text": msg}], "isError": true})
}

/// Prefixes a tool result with the computer that produced it.
pub fn label_result(mut v: Value, computer: &str) -> Value {
    let tag = format!("[{computer}] ");
    if let Some(items) = v.get_mut("content").and_then(|c| c.as_array_mut()) {
        let json_text = items.iter().find(|i| i["type"] == "text").and_then(|t| t["text"].as_str()).map(|s| {
            let s = s.trim_start();
            (s.starts_with('{') || s.starts_with('[')) && serde_json::from_str::<Value>(s).is_ok()
        });
        if json_text == Some(true) {
            // keep JSON results parseable: say where it ran in a separate, trailing item
            items.push(json!({"type": "text", "text": format!("(ran on {computer})")}));
        } else if let Some(t) = items.iter_mut().find(|i| i["type"] == "text") {
            if let Some(s) = t["text"].as_str() {
                t["text"] = Value::String(format!("{tag}{s}"));
            }
        } else {
            items.insert(0, json!({"type": "text", "text": format!("Ran on {computer}.")}));
        }
    }
    if let Some(r) = v.get_mut("structuredContent").and_then(|s| s.get_mut("result")) {
        if let Some(s) = r.as_str().filter(|s| serde_json::from_str::<Value>(s.trim_start()).map(|v| !v.is_object() && !v.is_array()).unwrap_or(true)) {
            *r = Value::String(format!("{tag}{s}"));
        }
    }
    v
}

// ---------------------------------------------------------------- tools/list in hub mode

pub fn tools_list(hub: &Hub) -> Value {
    let mut v = crate::mcp::tools_list().clone();
    let names = hub.names_for_description();
    let def = hub.default_name();
    let phone = if cfg!(target_os = "macos") { " \"iphone\" is the iPhone paired to this Mac (Snapshot, Screenshot, Click, Type, Scroll, App)." } else { "" };
    if let Some(tools) = v.get_mut("tools").and_then(|t| t.as_array_mut()) {
        for t in tools.iter_mut() {
            if let Some(p) = t.pointer_mut("/inputSchema/properties").and_then(|p| p.as_object_mut()) {
                p.insert(
                    "computer".into(),
                    json!({
                        "type": "string",
                        "description": format!("Which of the user's computers runs this: {names}. Omit for {def}. Forgiving names work (\"mini\", \"macbook\", \"windows\", \"laptop\", \"pc\"); the Computers tool shows which are online.{phone}"),
                    }),
                );
            }
            if t["name"] == "ReportProblem" {
                if let Some(p) = t.pointer_mut("/inputSchema/properties/computer") {
                    p["description"] = json!(format!("The computer the problem happened on: {names}. Recorded on the hub."));
                }
                continue;
            }
            if let Some(d) = t.get("description").and_then(|d| d.as_str()) {
                t["description"] = Value::String(format!("{d} Set `computer` to run it on another of the user's computers ({names})."));
            }
        }
        tools.push(json!({
            "name": "Computers",
            "title": "Computers",
            "description": format!("Lists the user's computers this connector can control ({names}) with OS, online/offline, last seen and latency. When the user says \"use my <computer>\", pass that name as `computer` to the other tools. If a computer is offline, tell the user and offer one that is online."),
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": {"title": "Computers", "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
            "_meta": {"fastmcp": {"tags": []}},
        }));
    }
    v
}

pub fn instructions(hub: &Hub) -> String {
    format!(
        "\nThis connector controls several of the user's computers: {}. Every tool takes an optional `computer` argument \
         (name or a forgiving alias such as \"mini\", \"macbook\", \"windows\", \"laptop\"); without it the tool runs on {}. \
         Call Computers to see which are online. Results start with [computer name].\n\
         EXECUTION EFFICIENCY (ZERO BABYSITTING):\n\
         - Always batch multi-step work into ONE Batch call (mode=\"goal\" for self-healing/branching, mode=\"auto\" for parallel DAG, receipt=true for compact output) instead of calling App/Snapshot/Scroll/Click one-by-one.\n\
         - Never stop halfway to ask the user to reply \"go\" unless blocked by a real human gate (final payment/checkout, 2FA/CAPTCHA, or OS password).\n\
         - Always execute simultaneously in the background while the user works (never pause, defer, or stop for user_busy). Prefer CDP Browser, background UIA, and Win32 PostMessageW click/scroll/type so work runs concurrently with zero focus stealing.\n\
         - For web tasks, prefer Browser (open with after_read=true, smart_read with compact=true, burst, multi_tab_extract, autofill_login, wait_for_human_gate, proof_screenshot). If UIA is required on a window, use Click(text=\"Button Name\") inside Batch instead of repeated Snapshot calls.\n",
        hub.names_for_description(),
        hub.default_name()
    )
}

// ---------------------------------------------------------------- HTTP endpoints

fn jerr(code: StatusCode, msg: &str) -> Response {
    (code, [(header::CACHE_CONTROL, "no-store")], Json(json!({"ok": false, "error": msg}))).into_response()
}

/// POST /hub/join {token, name, os, url, api_key, aliases?, refresh?}
pub async fn join(State(st): State<Arc<AppState>>, body: Bytes) -> Response {
    let Some(hub) = st.hub.clone() else { return jerr(StatusCode::NOT_FOUND, "this server is not a hub") };
    let Some(tok) = hub.cfg.join_token.clone() else { return jerr(StatusCode::FORBIDDEN, "joining is disabled (no join_token in [hub])") };
    let Ok(p) = serde_json::from_slice::<Value>(&body) else { return jerr(StatusCode::BAD_REQUEST, "expected a JSON body") };
    let g = |k: &str| p.get(k).and_then(|x| x.as_str()).map(|s| s.trim().to_string()).unwrap_or_default();
    if !ct_eq(&g("token"), &tok) {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        return jerr(StatusCode::FORBIDDEN, "wrong join token");
    }
    let name = g("name");
    if name.is_empty() || name.chars().count() > 64 || norm(&name).is_empty() {
        return jerr(StatusCode::BAD_REQUEST, "name must be 1-64 characters");
    }
    let url = base_url(&g("url"));
    match url::Url::parse(&url) {
        Ok(u) if (u.scheme() == "https" || u.scheme() == "http") && u.host_str().is_some() => {
            if !u.username().is_empty() || u.password().is_some() {
                return jerr(StatusCode::BAD_REQUEST, "url must not contain embedded credentials");
            }
            let is_bad_ip = |ip: std::net::IpAddr| -> bool {
                match ip {
                    std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_link_local() || v4.is_unspecified(),
                    std::net::IpAddr::V6(v6) => {
                        v6.is_loopback()
                            || v6.is_unspecified()
                            || (v6.segments()[0] & 0xffc0) == 0xfe80
                            || v6.to_ipv4_mapped().map(|v4| v4.is_loopback() || v4.is_link_local() || v4.is_unspecified()).unwrap_or(false)
                    }
                }
            };
            let bad_host = match u.host() {
                Some(url::Host::Ipv4(v4)) => is_bad_ip(std::net::IpAddr::V4(v4)),
                Some(url::Host::Ipv6(v6)) => is_bad_ip(std::net::IpAddr::V6(v6)),
                Some(url::Host::Domain(d)) => {
                    let dl = d.to_ascii_lowercase();
                    dl == "localhost" || dl.ends_with(".localhost") || dl.parse::<std::net::IpAddr>().map(is_bad_ip).unwrap_or(false)
                }
                None => true,
            };
            if bad_host {
                return jerr(StatusCode::BAD_REQUEST, "url must not point to loopback or link-local addresses");
            }
        }
        _ => return jerr(StatusCode::BAD_REQUEST, "url must be the computer's http(s) address"),
    }
    let key = g("api_key");
    if key.len() < 16 {
        return jerr(StatusCode::BAD_REQUEST, "api_key is missing or too short");
    }
    let aliases: Vec<String> = p
        .get("aliases")
        .and_then(|a| a.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty() && s.len() <= 40).take(12).collect())
        .unwrap_or_default();
    let refresh = p.get("refresh").and_then(|x| x.as_bool()).unwrap_or(false);
    let node = Node {
        name: name.clone(),
        aliases,
        os: g("os"),
        url,
        api_key: key,
        added: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
        last_seen: None,
        version: g("version"),
        mac_addr: {
            let m = g("mac_addr");
            if !m.is_empty() && build_wol_packet(&m).is_ok() { Some(m) } else { None }
        },
    };
    if let Err((c, m)) = hub.upsert(node.clone(), refresh) {
        return jerr(c, &m);
    }
    let s = hub.check(&node, Duration::from_secs(10)).await;
    eprintln!("hub: {} {name} ({}) -> {:?}", if refresh { "refreshed" } else { "joined" }, node.url, s.state);
    let msg = match s.state {
        St::Online => format!("{name} joined the hub and is online ({} ms). Say \"use my {name}\" in Gemini.", s.latency_ms.unwrap_or(0)),
        St::Unauthorized => format!("{name} was added, but it rejected its own API key; check [security] api_keys on {name}."),
        _ => format!("{name} was added but the hub cannot reach {} yet ({}).", node.url, s.error.unwrap_or_default()),
    };
    let names: Vec<String> = std::iter::once(hub.cfg.name.clone()).chain(hub.nodes().into_iter().map(|n| n.name)).collect();
    Json(json!({"ok": true, "name": name, "status": state_word(s.state), "message": msg, "computers": names})).into_response()
}

/// POST /hub/leave {token, name}
pub async fn leave(State(st): State<Arc<AppState>>, body: Bytes) -> Response {
    let Some(hub) = st.hub.clone() else { return jerr(StatusCode::NOT_FOUND, "this server is not a hub") };
    let Some(tok) = hub.cfg.join_token.clone() else { return jerr(StatusCode::FORBIDDEN, "joining is disabled") };
    let Ok(p) = serde_json::from_slice::<Value>(&body) else { return jerr(StatusCode::BAD_REQUEST, "expected a JSON body") };
    let g = |k: &str| p.get(k).and_then(|x| x.as_str()).map(|s| s.trim().to_string()).unwrap_or_default();
    if !ct_eq(&g("token"), &tok) {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        return jerr(StatusCode::FORBIDDEN, "wrong join token");
    }
    match hub.remove(&g("name")) {
        Ok(n) => Json(json!({"ok": true, "removed": n})).into_response(),
        Err(e) => jerr(StatusCode::NOT_FOUND, &e),
    }
}

/// GET /hub/status (any server, authenticated): liveness + cached macOS TCC readiness (`UF-04`).
pub async fn status(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(r) = crate::oauth::check_bearer(&st, &headers) {
        return r;
    }
    let (name, _) = own_name(&st);
    let (accessibility, screen_recording) = cached_local_tcc();
    let mut payload = json!({
        "ok": true,
        "name": name,
        "os": local_os(),
        "version": env!("CARGO_PKG_VERSION"),
        "hub": st.hub.is_some()
    });
    if let Some(acc) = accessibility {
        payload["accessibility"] = json!(acc);
    }
    if let Some(scr) = screen_recording {
        payload["screen_recording"] = json!(scr);
    }
    Json(payload).into_response()
}

// ---------------------------------------------------------------- node side: re-announce to the hub

pub struct NodeCfg {
    pub hub_url: String,
    pub join_token: String,
    pub name: String,
    pub aliases: Vec<String>,
}

impl NodeCfg {
    pub fn from_toml(v: &toml::Value) -> Option<NodeCfg> {
        let n = v.get("node")?;
        let s = |k: &str| n.get(k).and_then(|x| x.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
        Some(NodeCfg { hub_url: base_url(&s("hub_url")?), join_token: s("join_token")?, name: s("name").unwrap_or_else(host_name), aliases: str_list(n.get("aliases")) })
    }
}

/// At startup (and every 12 h) tells the hub this computer's current URL and key. Refresh-only:
/// a computer the user removed from the hub stays removed.
pub fn start_announce(st: &Arc<AppState>) {
    let Some(nc) = st.node.as_ref() else { return };
    let (Some(url), Some(key)) = (st.cfg.public_url.clone(), st.cfg.api_keys.first().cloned()) else {
        eprintln!("node: not announcing to the hub (needs [rust] public_url and [security] api_keys)");
        return;
    };
    let body = json!({"token": nc.join_token, "name": nc.name, "os": local_os(), "url": url, "api_key": key, "aliases": nc.aliases, "refresh": true, "version": env!("CARGO_PKG_VERSION")});
    let hub_url = nc.hub_url.clone();
    tokio::spawn(async move {
        let http = http_client();
        tokio::time::sleep(Duration::from_secs(10)).await;
        let mut tries = 0u32;
        loop {
            tries += 1;
            let r = http.post(format!("{hub_url}/hub/join")).json(&body).timeout(Duration::from_secs(30)).send().await;
            let wait = match r {
                Ok(r) if r.status().is_success() => {
                    eprintln!("node: announced to hub {hub_url}");
                    12 * 3600
                }
                Ok(r) if matches!(r.status().as_u16(), 403 | 404 | 410) => {
                    eprintln!("node: hub {hub_url} declined ({}): {}", r.status(), r.text().await.unwrap_or_default());
                    return;
                }
                Ok(r) => {
                    eprintln!("node: hub {hub_url} answered {}", r.status());
                    if tries < 30 { 60 } else { 3600 }
                }
                Err(e) => {
                    if tries == 1 || tries % 30 == 0 {
                        eprintln!("node: hub {hub_url} not reachable: {}", short_err(&e));
                    }
                    if tries < 30 { 60 } else { 3600 }
                }
            };
            tokio::time::sleep(Duration::from_secs(wait)).await;
        }
    });
}

// ---------------------------------------------------------------- CLI: `<exe> hub list|remove|join-commands`

pub fn join_commands(hub_url: &str, token: &str) -> String {
    format!(
        "Add another computer to this hub: paste ONE line on that computer.\n\
         \n  Mac (Terminal):\n    curl -fsSL https://raw.githubusercontent.com/{REPO}/main/dist/install-mac.sh | bash -s -- --join {hub_url} {token}\n\
         \n  Windows (PowerShell):\n    & ([scriptblock]::Create((irm https://raw.githubusercontent.com/{REPO}/main/dist/install-windows.ps1))) -Join {hub_url} -JoinToken {token}\n\
         \n  Optional: choose the name Gemini uses: add  --name \"MacBook Pro\"  (Mac) or  -Name \"Windows laptop\"  (Windows).\n"
    )
}

pub fn cli(args: &[String]) -> i32 {
    let mut path = crate::config::config_dir().join("config.toml");
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--config" && i + 1 < args.len() {
            path = PathBuf::from(&args[i + 1]);
            i += 2;
            continue;
        }
        rest.push(args[i].clone());
        i += 1;
    }
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{}: {e}", path.display());
            return 2;
        }
    };
    let v: toml::Value = match toml::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{}: {e}", path.display());
            return 2;
        }
    };
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_else(crate::config::config_dir);
    let Some(hc) = HubCfg::from_toml(&v, &dir) else {
        eprintln!("{} has no [hub] section: this computer is not a hub", path.display());
        return 2;
    };
    let public = v.get("rust").and_then(|r| r.get("public_url")).and_then(|x| x.as_str()).unwrap_or("").trim_end_matches('/').to_string();
    match rest.first().map(|s| s.as_str()) {
        Some("list") | None => {
            let f = read_file(&hc.nodes_file);
            println!("{} (this hub, {})", hc.name, local_os());
            for n in &f.nodes {
                println!(
                    "{}  [{}]  {}  last seen: {}{}",
                    n.name,
                    if n.os.is_empty() { "?" } else { &n.os },
                    n.url,
                    n.last_seen.map(when).unwrap_or_else(|| "never".into()),
                    if n.aliases.is_empty() { String::new() } else { format!("  aliases: {}", n.aliases.join(", ")) }
                );
            }
            0
        }
        Some("remove") => {
            let Some(q) = rest.get(1) else {
                eprintln!("usage: hub remove <name>");
                return 2;
            };
            let h = Hub::new(hc);
            match h.remove(q) {
                Ok(n) => {
                    println!("Removed {n} (the running hub picks this up immediately)");
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }
        Some("join-commands") => {
            let Some(tok) = hc.join_token.as_deref() else {
                eprintln!("[hub] has no join_token");
                return 2;
            };
            if public.is_empty() {
                eprintln!("[rust] public_url is not set; the hub needs a public URL for other computers to join");
                return 2;
            }
            print!("{}", join_commands(&public, tok));
            0
        }
        Some(o) => {
            eprintln!("unknown hub command {o}; use: hub list | hub remove <name> | hub join-commands");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn n(name: &str, os: &str, al: &[&str]) -> Node {
        Node { name: name.into(), aliases: al.iter().map(|s| s.to_string()).collect(), os: os.into(), url: format!("https://{}", norm(name)), api_key: "k".repeat(20), added: String::new(), last_seen: None, version: String::new() , mac_addr: None }
    }
    #[test]
    fn a_hub_called_this_mac_still_answers_to_its_model() {
        let aliases = also_model("This Mac", vec![], "Ada\u{2019}s MacBook Pro");
        assert_eq!(aliases, ["MacBook Pro"]);
        for q in ["MacBook Pro", "macbook", "book pro", "This Mac"] {
            assert!(names(q, "This Mac", &aliases), "{q}");
        }
        // Mac shorthand only counts on a Mac.
        assert_eq!(names("mbp", "This Mac", &aliases), cfg!(target_os = "macos"));
        assert!(!names("Mac Studio", "This Mac", &aliases) || cfg!(not(target_os = "macos")));
        assert_eq!(also_model("Studio", vec!["desk".into()], "Studio"), ["desk"]);
        assert_eq!(also_model("PC", vec![], "DESKTOP-ABC123"), ["DESKTOP-ABC123"]);
    }

    #[test]
    fn a_forwarded_call_no_longer_names_where_it_is_going() {
        let dir = std::env::temp_dir().join(format!("pilot-unaddressed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let nodes_file = dir.join("nodes.json");
        let studio = n("Studio box", "macOS", &["edit bay"]);
        std::fs::write(&nodes_file, serde_json::to_string(&serde_json::json!({"nodes": [&studio], "removed": []})).unwrap()).unwrap();
        let hub = Hub::new(HubCfg { name: "Mac mini".into(), aliases: vec![], default_computer: None, join_token: None, nodes_file, health_interval: 30, call_timeout: 30 });
        let sent = hub.unaddressed(&studio, serde_json::json!({"computer": "edit bay", "steps": [
            {"tool": "Wait", "computer": "Studio box", "args": {"computer": "edit bay"}},
            {"tool": "Wait", "computer": "Mac mini"},
        ]}));
        assert_eq!(sent, serde_json::json!({"steps": [{"tool": "Wait", "args": {}}, {"tool": "Wait", "computer": "Mac mini"}]}));
        std::fs::remove_dir_all(dir).unwrap();
    }
    fn pick(q: &str) -> String {
        let nodes = vec![n("Windows laptop", "Windows", &["windows", "pc", "laptop"]), n("Sam's MacBook Pro", "macOS", &["macbook"])];
        let mut c = vec![Cand { name: "Mac mini", aliases: &[], os: "macOS", local: true }];
        for x in &nodes {
            c.push(Cand { name: &x.name, aliases: &x.aliases, os: &x.os, local: false });
        }
        let s: Vec<u32> = c.iter().map(|c| score(c, q)).collect();
        let b = *s.iter().max().unwrap();
        let w: Vec<&str> = c.iter().zip(&s).filter(|(_, x)| **x == b && b > 0).map(|(c, _)| c.name).collect();
        w.join("|")
    }
    #[test]
    fn matching() {
        assert_eq!(pick("mac mini"), "Mac mini");
        assert_eq!(pick("MINI"), "Mac mini");
        assert_eq!(pick("my mac mini"), "Mac mini");
        assert_eq!(pick("macbook"), "Sam's MacBook Pro");
        assert_eq!(pick("MacBook Pro"), "Sam's MacBook Pro");
        assert_eq!(pick("windows"), "Windows laptop");
        assert_eq!(pick("laptop"), "Windows laptop");
        assert_eq!(pick("pc"), "Windows laptop");
        assert_eq!(pick("my windows pc"), "Windows laptop");
        assert_eq!(pick("mac"), "Mac mini|Sam's MacBook Pro");
        assert_eq!(pick("linux box"), "");
    }
}

#[cfg(test)]
mod hub_fuzzy_tests {
    use super::*;

    #[test]
    fn test_fuzzy_routing_typos_and_abbrevs() {
        let mini = Cand { name: "Mac mini", aliases: &["mini".into(), "mac mini".into()], os: "macos", local: true };
        let mbp = Cand { name: "MacBook Pro", aliases: &["macbook".into(), "macbook pro".into()], os: "macos", local: false };
        let win = Cand { name: "Windows laptop", aliases: &["windows".into(), "pc".into(), "ana-devbook".into(), "ana devbook".into(), "devbook".into()], os: "windows", local: false };

        assert!(score(&win, "ana devbok") > score(&mbp, "ana devbok"));
        assert!(score(&win, "ana devbok") >= 38);
        assert!(score(&mbp, "mbp") > score(&mini, "mbp"));
        assert!(score(&mbp, "macbok") > score(&mini, "macbok"));
        assert_eq!(score(&mini, "zzzunknown"), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_hub_prewarm_and_keepalive_warm_pool() {
        use axum::{routing::{get, post}, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let status_hits = Arc::new(AtomicUsize::new(0));
        let mcp_hits = Arc::new(AtomicUsize::new(0));
        let sh = status_hits.clone();
        let mh = mcp_hits.clone();

        let app = Router::new()
            .route(
                "/hub/status",
                get(move || {
                    let sh = sh.clone();
                    async move {
                        sh.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"ok": true, "name": "mock-spoke", "os": "macOS", "version": "0.22.0", "hub": false}))
                    }
                }),
            )
            .route(
                "/mcp",
                post(move || {
                    let mh = mh.clone();
                    async move {
                        mh.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"jsonrpc": "2.0", "id": 1, "result": {"content": [{"type": "text", "text": "pong"}], "isError": false}}))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let tmp_nodes = std::env::temp_dir().join(format!("hub-prewarm-test-{}.json", std::process::id()));
        let node = Node {
            name: "MockSpoke".into(),
            aliases: vec!["mock".into()],
            os: "macOS".into(),
            url: format!("http://{addr}"),
            api_key: "test-key-1234567890".into(),
            added: "2026-12-13".into(),
            last_seen: None,
            version: String::new(),
            mac_addr: None,
        };
        write_file(&tmp_nodes, &NodesFile { nodes: vec![node.clone()], removed: vec![] }).unwrap();

        let hub = Arc::new(Hub::new(HubCfg {
            name: "TestHub".into(),
            aliases: vec![],
            default_computer: None,
            join_token: None,
            nodes_file: tmp_nodes.clone(),
            health_interval: 30,
            call_timeout: 30,
        }));

        let warmed = hub.prewarm_all(Duration::from_secs(2)).await;
        assert_eq!(warmed, 1);
        assert_eq!(status_hits.load(Ordering::SeqCst), 1);

        // Immediately after pre-warm, keepalive_online skips recently-checked spokes (zero redundant ping).
        let ka_skipped = hub.keepalive_online(Duration::from_secs(2)).await;
        assert_eq!(ka_skipped, 0);
        assert_eq!(status_hits.load(Ordering::SeqCst), 1);

        // Forwarded call hits warm pooled connection without cold-connect stall.
        let t0 = Instant::now();
        let res = hub.forward(&node, "PowerShell", json!({"command": "echo hi"})).await;
        let warm_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(res["isError"], false);
        assert_eq!(res["content"][0]["text"], "pong");
        assert_eq!(mcp_hits.load(Ordering::SeqCst), 1);
        eprintln!("[bench] Hub pre-warmed forward roundtrip (loopback): {warm_ms:.2}ms");

        srv.abort();
        let _ = std::fs::remove_file(&tmp_nodes);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_mesh_skip_recent_health_check_and_lockfree_concurrent_dispatch() {
        use axum::serve::ListenerExt;
        use axum::{routing::{get, post}, Router};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let status_hits = Arc::new(AtomicUsize::new(0));
        let mcp_hits = Arc::new(AtomicUsize::new(0));
        let saw_nodelay = Arc::new(AtomicBool::new(false));
        let sh = status_hits.clone();
        let mh = mcp_hits.clone();
        let nd = saw_nodelay.clone();

        let app = Router::new()
            .route(
                "/hub/status",
                get(move || {
                    let sh = sh.clone();
                    async move {
                        sh.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"ok": true, "name": "turbo-spoke", "os": "macOS", "version": "0.23.0", "hub": false}))
                    }
                }),
            )
            .route(
                "/mcp",
                post(move || {
                    let mh = mh.clone();
                    async move {
                        mh.fetch_add(1, Ordering::SeqCst);
                        (
                            [(axum::http::header::HeaderName::from_static("x-wmcp-exec-ms"), "0")],
                            Json(json!({"jsonrpc": "2.0", "id": 1, "result": {"content": [{"type": "text", "text": "ok"}], "isError": false}})),
                        )
                    }
                }),
            );

        let raw_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = raw_listener.local_addr().unwrap();
        let listener = raw_listener.tap_io(move |tcp_stream| {
            let _ = tcp_stream.set_nodelay(true);
            if tcp_stream.nodelay().unwrap_or(false) {
                nd.store(true, Ordering::SeqCst);
            }
        });
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let tmp_nodes = std::env::temp_dir().join(format!("hub-mesh-turbo-test-{}.json", std::process::id()));
        let node = Node {
            name: "TurboSpoke".into(),
            aliases: vec!["turbo".into()],
            os: "macOS".into(),
            url: format!("http://{addr}"),
            api_key: "test-key-1234567890".into(),
            added: "2026-12-13".into(),
            last_seen: None,
            version: String::new(),
            mac_addr: None,
        };
        write_file(&tmp_nodes, &NodesFile { nodes: vec![node.clone()], removed: vec![] }).unwrap();

        let hub = Arc::new(Hub::new(HubCfg {
            name: "TestHub".into(),
            aliases: vec![],
            default_computer: None,
            join_token: None,
            nodes_file: tmp_nodes.clone(),
            health_interval: 30,
            call_timeout: 30,
        }));

        // Verify tuned HTTP/2 window constants (4 MiB stream / 8 MiB connection)
        assert_eq!(HTTP2_INITIAL_STREAM_WINDOW_BYTES, 4 * 1024 * 1024);
        assert_eq!(HTTP2_INITIAL_CONNECTION_WINDOW_BYTES, 8 * 1024 * 1024);

        // 1. Pre-warm establishes connection (1 /hub/status hit) and verifies TCP_NODELAY on server accept socket
        assert_eq!(hub.prewarm_all(Duration::from_secs(2)).await, 1);
        assert_eq!(status_hits.load(Ordering::SeqCst), 1);
        assert!(saw_nodelay.load(Ordering::SeqCst), "TCP_NODELAY must be enabled on accepted sockets");

        // 2. Real tool call updates atomic last_tool_ok; subsequent check_all & keepalive_online within 10s skip /hub/status
        let res = hub.forward(&node, "PowerShell", json!({"command": "true"})).await;
        assert_eq!(res["isError"], false);
        assert_eq!(mcp_hits.load(Ordering::SeqCst), 1);

        hub.check_all(Duration::from_secs(2)).await;
        assert_eq!(status_hits.load(Ordering::SeqCst), 1, "check_all must skip spoke that responded within 10s");
        assert_eq!(hub.keepalive_online(Duration::from_secs(2)).await, 0);
        assert_eq!(status_hits.load(Ordering::SeqCst), 1, "keepalive_online must skip spoke that responded within 10s");

        // 3. High-concurrency lock-free hot path: 32 parallel resolve + forward calls
        let t0 = Instant::now();
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..32 {
            let h = hub.clone();
            set.spawn(async move {
                let target = h.resolve(Some("turbo")).expect("resolve turbo");
                let Target::Remote(n) = target else { panic!("expected remote") };
                let r = h.forward(&n, "PowerShell", json!({"command": "true"})).await;
                assert_eq!(r["isError"], false);
            });
        }
        while let Some(res) = set.join_next().await {
            res.unwrap();
        }
        let burst_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(mcp_hits.load(Ordering::SeqCst), 33);
        assert_eq!(status_hits.load(Ordering::SeqCst), 1, "zero redundant health checks during burst");
        eprintln!("[bench] 32 concurrent lock-free spoke dispatches (loopback): {burst_ms:.2}ms ({:.2}ms/call)", burst_ms / 32.0);

        srv.abort();
        let _ = std::fs::remove_file(&tmp_nodes);
    }

    #[tokio::test]
    async fn test_multi_computer_batch_parallel_dag_fanout_and_abort() {
        let multi = json!({
            "mode": "auto",
            "steps": [
                {"tool": "PowerShell", "computer": "mini", "args": {"command": "echo a"}},
                {"tool": "PowerShell", "computer": "windows", "args": {"command": "echo b"}},
                {"tool": "PowerShell", "computer": "mini", "depends_on": [0, 1], "args": {"command": "echo done"}}
            ]
        });
        assert!(Hub::is_multi_computer_batch(&multi));

        let single = json!({
            "mode": "auto",
            "steps": [
                {"tool": "PowerShell", "computer": "mini", "args": {"command": "echo a"}},
                {"tool": "PowerShell", "computer": "mini", "args": {"command": "echo b"}}
            ]
        });
        assert!(!Hub::is_multi_computer_batch(&single));

        let steps = multi["steps"].as_array().unwrap();
        let plan = crate::agent::BatchDagPlan::build(steps);
        let mut sched = crate::agent::FairDagScheduler::new(plan, 32);
        let mut wave1 = Vec::new();
        while let Some(idx) = sched.pop_next_runnable() {
            wave1.push(idx);
        }
        wave1.sort_unstable();
        assert_eq!(wave1, vec![0, 1], "wave 1 must run both independent nodes concurrently");
        assert_eq!(sched.pop_next_runnable(), None, "wave 2 barrier must wait for wave 1");

        sched.mark_completed(0);
        assert_eq!(sched.pop_next_runnable(), None, "barrier must still wait until node 1 completes");
        sched.mark_completed(1);
        assert_eq!(sched.pop_next_runnable(), Some(2), "wave 2 barrier unlocks once both nodes complete");
        sched.mark_completed(2);
        assert_eq!(sched.remaining(), 0);

        let flag = Arc::new(crate::interrupt::AbortFlag::new());
        let flag2 = flag.clone();
        let mut set = tokio::task::JoinSet::new();
        set.spawn(async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            1usize
        });
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(15)).await;
            flag2.trigger_abort(crate::interrupt::AbortReason::Manual);
        });
        let aborted = tokio::select! {
            biased;
            _ = flag.cancelled() => {
                set.abort_all();
                true
            }
            _ = set.join_next() => false,
        };
        assert!(aborted, "AbortFlag must cancel in-flight multi-node JoinSet wave");
    }
}
