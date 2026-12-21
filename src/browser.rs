//! Background Browser automation tool via Chrome DevTools Protocol (CDP).
//! Works completely in the background (even when Chrome/Edge is minimized or behind other windows)
//! without stealing focus or moving the real mouse/keyboard. Designed for job applications and web forms.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Value};

use crate::AppState;

const NO_CDP_HELP: &str = "Dedicated browser is offline on 127.0.0.1:9223. Use Browser(action='launch_signed_in') to open its separate automation profile.";

#[derive(Clone, Debug)]
pub struct TabInfo {
    pub id: String,
    pub title: String,
    pub url: String,
    pub ws: String,
}

/// Candidate CDP endpoints: (port, from_signed_in_profile, label, optional browser WS path from DevToolsActivePort line 2).
fn candidate_ports(explicit: Option<u16>) -> Vec<(u16, bool, &'static str, Option<String>)> {
    match explicit {
        None | Some(9223) => vec![(9223, true, "Pilot automation profile", None)],
        _ => Vec::new(),
    }
}

pub fn score_browser_candidate(from_signed_in_profile: bool, browser_ua: &str, tabs: &[TabInfo]) -> i32 {
    let mut score = 0i32;
    if from_signed_in_profile {
        score += 100;
    }
    let ua_low = browser_ua.to_ascii_lowercase();
    if !ua_low.contains("headless") {
        score += 50;
    }
    if ua_low.contains("chrome") || ua_low.contains("edg") || ua_low.contains("brave") {
        score += 15;
    }
    let real_tabs = tabs
        .iter()
        .filter(|t| t.url.starts_with("http://") || t.url.starts_with("https://"))
        .count();
    score += (real_tabs.min(10) as i32) * 3;
    score
}

fn http_req(port: u16, method: &str, path: &str, timeout_ms: u64) -> Option<(u16, String)> {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(80)).ok()?;
    crate::cdp_pool::configure_tcp_stream(&s, timeout_ms);
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let mut header_end: Option<usize> = None;
    let mut content_len: Option<usize> = None;
    loop {
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if header_end.is_none() {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let hdr = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr.lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    content_len = v.trim().parse::<usize>().ok();
                                }
                            }
                        }
                    }
                }
                if let (Some(he), Some(cl)) = (header_end, content_len) {
                    if buf.len() >= he + cl {
                        buf.truncate(he + cl);
                        break;
                    }
                }
            }
            Err(_) => break,
        }
    }
    let t = String::from_utf8_lossy(&buf).to_string();
    let (head, body) = t.split_once("\r\n\r\n")?;
    let code = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    Some((code, body.to_string()))
}

const TARGET_CACHE_TTL: Duration = Duration::from_secs(2);

#[derive(Default)]
struct TargetDiscoveryCache {
    by_query: HashMap<Option<u16>, (Instant, u16, Vec<TabInfo>)>,
    by_port: HashMap<u16, (Instant, Vec<TabInfo>)>,
}

impl TargetDiscoveryCache {
    fn get(&self, explicit_port: Option<u16>, now: Instant, ttl: Duration) -> Option<(u16, Vec<TabInfo>)> {
        if let Some((ts, port, tabs)) = self.by_query.get(&explicit_port) {
            if now.saturating_duration_since(*ts) < ttl && !tabs.is_empty() {
                return Some((*port, tabs.clone()));
            }
        }
        if let Some(p) = explicit_port {
            if let Some((ts, tabs)) = self.by_port.get(&p) {
                if now.saturating_duration_since(*ts) < ttl && !tabs.is_empty() {
                    return Some((p, tabs.clone()));
                }
            }
        }
        None
    }

    fn insert(&mut self, explicit_port: Option<u16>, port: u16, tabs: Vec<TabInfo>, now: Instant) {
        if tabs.is_empty() {
            return;
        }
        self.by_port.insert(port, (now, tabs.clone()));
        self.by_query.insert(explicit_port, (now, port, tabs));
    }

    fn invalidate_port(&mut self, port: u16) {
        self.by_port.remove(&port);
        self.by_query.retain(|_, (_, p, _)| *p != port);
    }

    fn invalidate_all(&mut self) {
        self.by_port.clear();
        self.by_query.clear();
    }
}

static DISCOVERY_CACHE: OnceLock<RwLock<TargetDiscoveryCache>> = OnceLock::new();

fn discovery_cache() -> &'static RwLock<TargetDiscoveryCache> {
    DISCOVERY_CACHE.get_or_init(|| RwLock::new(TargetDiscoveryCache::default()))
}

pub fn invalidate_discovery_cache() {
    if let Some(c) = DISCOVERY_CACHE.get() {
        if let Ok(mut g) = c.write() {
            g.invalidate_all();
        }
    }
    invalidate_cdp_preflight_target();
}

pub fn invalidate_discovery_cache_port(port: u16) {
    if let Some(c) = DISCOVERY_CACHE.get() {
        if let Ok(mut g) = c.write() {
            g.invalidate_port(port);
        }
    }
    invalidate_cdp_preflight_target();
}

fn discover_port_and_tabs(explicit_port: Option<u16>) -> Result<(u16, Vec<TabInfo>), String> {
    if explicit_port.is_some_and(|p| p != 9223) { return Err("CDP restricted to the isolated profile on 9223".into()); }
    let now = Instant::now();
    if let Ok(g) = discovery_cache().read() {
        if let Some(hit) = g.get(explicit_port, now, TARGET_CACHE_TTL) {
            return Ok(hit);
        }
    }
    let res = discover_port_and_tabs_uncached(explicit_port);
    if let Ok((port, ref tabs)) = res {
        if let Ok(mut g) = discovery_cache().write() {
            g.insert(explicit_port, port, tabs.clone(), Instant::now());
        }
    }
    res
}

fn discover_port_and_tabs_uncached(explicit_port: Option<u16>) -> Result<(u16, Vec<TabInfo>), String> {
    discover_from_candidates(candidate_ports(explicit_port), explicit_port, 2500)
}

fn discover_from_candidates(
    candidates: Vec<(u16, bool, &'static str, Option<String>)>,
    explicit_port: Option<u16>,
    _ws_timeout_ms: u64,
) -> Result<(u16, Vec<TabInfo>), String> {
    let mut best: Option<(i32, u16, Vec<TabInfo>)> = None;
    let mut skipped_404_diag: Option<String> = None;
    for (port, from_profile, label, _ws_path) in candidates {
        let mut discovered: Option<(String, Vec<TabInfo>)> = None;
        if let Some((code, body)) = http_req(port, "GET", "/json/list", 1500) {
            if code == 200 {
                if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&body) {
                    let tabs: Vec<TabInfo> = items
                        .into_iter()
                        .filter(|p| p["type"] == "page")
                        .filter_map(|p| {
                            Some(TabInfo {
                                id: p["id"].as_str()?.to_string(),
                                title: p["title"].as_str().unwrap_or("").to_string(),
                                url: p["url"].as_str().unwrap_or("").to_string(),
                                ws: p["webSocketDebuggerUrl"].as_str().unwrap_or("").to_string(),
                            })
                        })
                        .collect();
                    // Skip extra /json/version HTTP round-trip when this candidate will be returned immediately.
                    let need_score = !(explicit_port.is_some() || (from_profile && !tabs.is_empty()));
                    let browser_ua = if need_score {
                        http_req(port, "GET", "/json/version", 600)
                            .and_then(|(vc, vb)| if vc == 200 { serde_json::from_str::<Value>(&vb).ok() } else { None })
                            .and_then(|v| v["Browser"].as_str().map(String::from))
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    discovered = Some((browser_ua, tabs));
                }
            } else if code == 404 && skipped_404_diag.is_none() {
                // NEVER WebSocket-probe a DevToolsActivePort whose HTTP /json/list returned 404:
                // Chrome 136-158+ default-profile debugging spawns a new "Allow remote debugging?"
                // modal sheet on every WebSocket connect attempt.
                skipped_404_diag = Some(format!(
                    "{label} on 127.0.0.1:{port} returned HTTP 404 on /json/list (Chrome 136-158+ consent-gated default-profile debugging); skipped automatic WebSocket probe to prevent 'Allow remote debugging?' popups. Call Browser(action='launch_signed_in') to launch the zero-prompt persistent profile (~/.mac-mcp/chrome-profile on port 9223)."
                ));
            }
        }
        if let Some((browser_ua, tabs)) = discovered {
            let score = score_browser_candidate(from_profile, &browser_ua, &tabs);
            if explicit_port.is_some() || (from_profile && !tabs.is_empty()) {
                return Ok((port, tabs));
            }
            if best.as_ref().map(|b| score > b.0).unwrap_or(true) {
                best = Some((score, port, tabs));
            }
        }
    }
    if let Some((_, port, tabs)) = best {
        return Ok((port, tabs));
    }
    Err(skipped_404_diag.unwrap_or_else(os_cdp_help))
}

fn os_cdp_help() -> String {
    NO_CDP_HELP.into()
}

pub(crate) fn dedicated_automation_profile_dir() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    {
        std::env::var("HOME")
            .ok()
            .filter(|h| !h.is_empty())
            .map(|h| std::path::PathBuf::from(h).join(".mac-mcp").join("chrome-profile"))
    }
    #[cfg(windows)]
    {
        std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|la| !la.is_empty())
            .map(|la| std::path::PathBuf::from(la).join("WindowsMCP-Chrome"))
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        std::env::var("HOME")
            .ok()
            .filter(|h| !h.is_empty())
            .map(|h| std::path::PathBuf::from(h).join(".mac-mcp").join("chrome-profile"))
    }
}

fn launch_signed_in_browser(port: u16) -> Result<String, String> {
    if port != 9223 { return Err("Only the dedicated automation profile on port 9223 is enabled".into()); }
    if let Ok((_, tabs)) = discover_port_and_tabs(Some(port)) {
        return Ok(format!("Automation browser ready on {port} ({} tabs).", tabs.len()));
    }
    let dir = dedicated_automation_profile_dir().ok_or("Missing automation profile directory")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    let candidates = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    ];
    #[cfg(windows)]
    let candidates = [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ];
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let candidates = ["/usr/bin/google-chrome", "/usr/bin/chromium", "/usr/bin/chromium-browser", "/snap/bin/chromium"];
    let bin = candidates.iter().find(|p| Path::new(p).exists()).ok_or("No supported browser found")?;
    let mut launch = std::process::Command::new(bin);
    launch.args(["--remote-debugging-port=9223", "--remote-debugging-address=127.0.0.1",
        &format!("--user-data-dir={}", dir.display()), "--no-first-run", "--no-default-browser-check",
        "--start-minimized", "about:blank"]);
    launch.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null()).spawn().map_err(|e| format!("Automation browser launch failed: {e}"))?;
    invalidate_discovery_cache();
    for _ in 0..70 {
        crate::interrupt::check_interrupt()?;
        if let Ok((_, tabs)) = discover_port_and_tabs_uncached(Some(port)) {
            return Ok(format!("Automation browser ready on {port} ({} tabs).", tabs.len()));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(NO_CDP_HELP.into())
}

fn pick_tab<'a>(tabs: &'a [TabInfo], tab_spec: Option<&str>) -> Result<&'a TabInfo, String> {
    if tabs.is_empty() {
        return Err("No open page tabs found on the browser debug port. Use action='open' to create one.".into());
    }
    let Some(spec) = tab_spec.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(&tabs[0]);
    };
    if let Ok(idx) = spec.parse::<usize>() {
        if idx < tabs.len() {
            return Ok(&tabs[idx]);
        }
    }
    if let Some(t) = tabs.iter().find(|t| t.id == spec || t.id.starts_with(spec)) {
        return Ok(t);
    }
    let low = spec.to_lowercase();
    if let Some(t) = tabs
        .iter()
        .find(|t| t.title.to_lowercase().contains(&low) || t.url.to_lowercase().contains(&low))
    {
        return Ok(t);
    }
    Err(format!(
        "No tab matching '{spec}'. Available tabs:\n{}",
        format_tabs(tabs)
    ))
}

fn format_tabs(tabs: &[TabInfo]) -> String {
    if tabs.is_empty() {
        return "No open page tabs.".into();
    }
    tabs.iter()
        .enumerate()
        .map(|(i, t)| format!("[{i}] id={} | {} | {}", t.id, t.title, t.url))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn extract_main_frame_id(ws_url: &str, target_id: Option<&str>) -> Option<String> {
    if let Some(tid) = target_id.filter(|s| !s.is_empty()) {
        return Some(tid.to_string());
    }
    if let Some((_, rest)) = ws_url.split_once("/devtools/page/") {
        let id = rest.split(['#', '?', '/']).next().unwrap_or("").trim();
        if !id.is_empty() {
            return Some(id.to_string());
        }
    }
    None
}

pub(crate) struct WsCdp {
    pool_key: String,
    ws_url: String,
    target_id: Option<String>,
    main_frame_id: Option<String>,
    timeout_ms: u64,
    sock: Option<tungstenite::WebSocket<TcpStream>>,
    next_id: i64,
    was_pooled: bool,
    poisoned: bool,
    enabled_domains: u8,
    session_id: Option<String>,
    execution_context_id: Option<i64>,
    tx_buf: Vec<u8>,
}

impl WsCdp {
    pub(crate) fn connect(ws_url: &str, timeout_ms: u64) -> Result<Self, String> {
        let (base_ws, target_id) = match ws_url.split_once("#target=") {
            Some((b, t)) => (b, Some(t.to_string())),
            None => (ws_url, None),
        };
        let main_frame_id = extract_main_frame_id(base_ws, target_id.as_deref());
        let (sock, next_id, was_pooled, enabled_domains, session_id, execution_context_id) =
            match crate::cdp_pool::checkout_session_ctx(ws_url, base_ws, timeout_ms) {
                Ok(v) => v,
                Err(e) => {
                    invalidate_discovery_cache();
                    return Err(e);
                }
            };
        let mut this = Self {
            pool_key: ws_url.to_string(),
            ws_url: base_ws.to_string(),
            target_id: target_id.clone(),
            main_frame_id,
            timeout_ms,
            sock: Some(sock),
            next_id,
            was_pooled,
            poisoned: false,
            enabled_domains,
            session_id,
            execution_context_id,
            tx_buf: Vec::with_capacity(512),
        };
        // Only attach if we do not already hold a warm pooled session_id for this target.
        if let Some(tid) = target_id {
            if this.session_id.is_none() {
                let att = match this.call("Target.attachToTarget", json!({"targetId": tid, "flatten": true})) {
                    Ok(v) => v,
                    Err(e) => {
                        invalidate_discovery_cache();
                        return Err(e);
                    }
                };
                let sid = att["sessionId"]
                    .as_str()
                    .ok_or("Target.attachToTarget did not return sessionId")?
                    .to_string();
                this.session_id = Some(sid);
            }
        }
        Ok(this)
    }

    fn set_socket_timeout(&mut self, timeout_ms: u64) {
        self.timeout_ms = timeout_ms;
        if let Some(sock) = self.sock.as_ref() {
            crate::cdp_pool::configure_tcp_stream(sock.get_ref(), timeout_ms);
        }
    }

    fn is_stale_error(e: &str) -> bool {
        // Never treat a slow-page / renderer-boot SO_RCVTIMEO read timeout as a stale pooled
        // socket, or call_pipeline / eval_raw will reconnect and double-wait the full timeout.
        if e.contains("timed out")
            || e.contains("Resource temporarily unavailable")
            || e.contains("WouldBlock")
        {
            return false;
        }
        e.contains("cdp send")
            || e.contains("cdp read")
            || e.contains("Session with given id")
            || e.contains("No target with given id")
            || e.contains("Target closed")
    }

    fn reconnect_once(&mut self) -> Result<(), String> {
        invalidate_discovery_cache();
        self.was_pooled = false;
        self.enabled_domains = 0;
        self.execution_context_id = None;
        if let Some(mut old) = self.sock.take() {
            let _ = old.close(None);
        }
        crate::cdp_pool::note_reconnect();
        let fresh = crate::cdp_pool::connect_fresh(&self.ws_url, self.timeout_ms)?;
        self.sock = Some(fresh);
        self.next_id = 1;
        if let Some(tid) = self.target_id.clone() {
            self.session_id = None;
            match self.call_once("Target.attachToTarget", &json!({"targetId": tid, "flatten": true})) {
                Ok(att) => {
                    let Some(sid) = att["sessionId"].as_str() else {
                        self.poisoned = true;
                        return Err("reconnect Target.attachToTarget missing sessionId".into());
                    };
                    self.session_id = Some(sid.to_string());
                }
                Err(ae) => {
                    self.poisoned = true;
                    return Err(format!("reconnect attach failed: {ae}"));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn ensure_domain(&mut self, domain_bit: u8, method: &str) -> Result<(), String> {
        if (self.enabled_domains & domain_bit) != 0 {
            return Ok(());
        }
        self.call(method, json!({}))?;
        self.enabled_domains |= domain_bit;
        Ok(())
    }

    /// Passively tracks execution context lifecycle events arriving on the socket (zero extra RTTs).
    fn observe_event(&mut self, v: &Value) {
        if let Some(ref wsid) = self.session_id {
            if v.get("sessionId").and_then(|x| x.as_str()) != Some(wsid.as_str()) {
                return;
            }
        }
        let Some(method) = v.get("method").and_then(|x| x.as_str()) else {
            return;
        };
        let params = &v["params"];
        match method {
            "Runtime.executionContextCreated" => {
                let ctx = &params["context"];
                let aux = &ctx["auxData"];
                let is_default = aux["isDefault"].as_bool().unwrap_or(false);
                let is_main_world = aux["type"].as_str().map(|t| t == "default").unwrap_or(true);
                if is_default && is_main_world {
                    let ctx_frame = aux["frameId"].as_str();
                    let matches_main = match (&self.main_frame_id, ctx_frame) {
                        (Some(main_fid), Some(cf)) => cf == main_fid.as_str(),
                        (Some(_), None) => true,
                        (None, Some(_)) => self.execution_context_id.is_none(),
                        (None, None) => true,
                    };
                    if matches_main {
                        if let Some(cid) = ctx["id"].as_i64() {
                            self.execution_context_id = Some(cid);
                        }
                    }
                }
            }
            "Runtime.executionContextDestroyed" => {
                if let Some(cid) = params["executionContextId"].as_i64() {
                    if self.execution_context_id == Some(cid) {
                        self.execution_context_id = None;
                    }
                }
            }
            "Runtime.executionContextsCleared" => {
                self.execution_context_id = None;
            }
            "Page.frameNavigated" => {
                if params["frame"].get("parentId").and_then(|x| x.as_str()).is_none() {
                    if let Some(fid) = params["frame"]["id"].as_str().filter(|s| !s.is_empty()) {
                        self.main_frame_id = Some(fid.to_string());
                    }
                    self.execution_context_id = None;
                }
            }
            _ => {}
        }
    }

    #[inline]
    fn should_parse_incoming(txt: &str) -> bool {
        txt.contains("\"id\":")
            || txt.contains("executionContext")
            || txt.contains("frameNavigated")
    }

    fn read_response_for(&mut self, id: i64, method: &str) -> Result<Value, String> {
        let deadline = Instant::now() + Duration::from_millis(self.timeout_ms.max(1_500));
        loop {
            if Instant::now() > deadline {
                return Err(format!("cdp {method} timed out"));
            }
            let m = {
                let sock = self.sock.as_mut().ok_or("cdp socket closed")?;
                sock.read().map_err(|e| format!("cdp read {method}: {e}"))?
            };
            let txt = m.to_text().unwrap_or("");
            if !Self::should_parse_incoming(txt) {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(txt) else {
                continue;
            };
            if v.get("id").is_none() {
                self.observe_event(&v);
                continue;
            }
            if v["id"] != id {
                continue;
            }
            if let Some(err) = v.get("error") {
                return Err(format!("cdp {method} error: {err}"));
            }
            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    fn call_once(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let mut buf = std::mem::take(&mut self.tx_buf);
        let enc_res = crate::cdp_pool::encode_cdp_request(
            id,
            method,
            params,
            self.session_id.as_deref(),
            &mut buf,
        );
        if let Err(e) = enc_res {
            self.tx_buf = buf;
            return Err(e);
        }
        let send_res = {
            let text = std::str::from_utf8(&buf).map_err(|e| format!("cdp utf8 {method}: {e}"))?;
            let sock = self.sock.as_mut().ok_or("cdp socket closed")?;
            sock.send(tungstenite::Message::text(text))
                .map_err(|e| format!("cdp send {method}: {e}"))
        };
        self.tx_buf = buf;
        send_res?;
        self.read_response_for(id, method)
    }

    fn eval_raw_once(
        &mut self,
        expr: &str,
        return_by_value: bool,
        await_promise: bool,
        guarded: bool,
    ) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let mut buf = std::mem::take(&mut self.tx_buf);
        let enc_res = crate::cdp_pool::encode_runtime_evaluate(
            id,
            expr,
            return_by_value,
            await_promise,
            self.execution_context_id,
            self.session_id.as_deref(),
            guarded,
            &mut buf,
        );
        if let Err(e) = enc_res {
            self.tx_buf = buf;
            return Err(e);
        }
        let send_res = {
            let text = std::str::from_utf8(&buf).map_err(|e| format!("cdp utf8 Runtime.evaluate: {e}"))?;
            let sock = self.sock.as_mut().ok_or("cdp socket closed")?;
            sock.send(tungstenite::Message::text(text))
                .map_err(|e| format!("cdp send Runtime.evaluate: {e}"))
        };
        self.tx_buf = buf;
        send_res?;
        self.read_response_for(id, "Runtime.evaluate")
    }

    fn eval_raw(
        &mut self,
        expr: &str,
        return_by_value: bool,
        await_promise: bool,
        guarded: bool,
    ) -> Result<Value, String> {
        match self.eval_raw_once(expr, return_by_value, await_promise, guarded) {
            Ok(v) => Ok(v),
            Err(e) if self.was_pooled && Self::is_stale_error(&e) => {
                self.reconnect_once()?;
                match self.eval_raw_once(expr, return_by_value, await_promise, guarded) {
                    Ok(v) => Ok(v),
                    Err(e2) => {
                        self.poisoned = true;
                        invalidate_discovery_cache();
                        Err(e2)
                    }
                }
            }
            Err(e) => {
                if e.contains("cdp send") || e.contains("cdp read") || e.contains("timed out") {
                    self.poisoned = true;
                    invalidate_discovery_cache();
                }
                Err(e)
            }
        }
    }

    fn call_pipeline_once(&mut self, calls: &[(&str, Value)]) -> Result<Vec<Value>, String> {
        if calls.is_empty() {
            return Ok(Vec::new());
        }
        let start_id = self.next_id;
        let n = calls.len();
        self.next_id += n as i64;
        let deadline = Instant::now() + Duration::from_millis(self.timeout_ms.max(1_500));
        let mut buf = std::mem::take(&mut self.tx_buf);
        let write_res: Result<(), String> = (|| {
            let sid = self.session_id.as_deref();
            let sock = self.sock.as_mut().ok_or("cdp socket closed")?;
            for (i, (method, params)) in calls.iter().enumerate() {
                let id = start_id + i as i64;
                crate::cdp_pool::encode_cdp_request(id, method, params, sid, &mut buf)?;
                let text = std::str::from_utf8(&buf).map_err(|e| format!("cdp utf8 {method}: {e}"))?;
                sock.write(tungstenite::Message::text(text))
                    .map_err(|e| format!("cdp send {method}: {e}"))?;
            }
            sock.flush().map_err(|e| format!("cdp send flush: {e}"))?;
            Ok(())
        })();
        self.tx_buf = buf;
        write_res?;

        let mut results: Vec<Option<Value>> = vec![None; n];
        let mut remaining = n;
        let mut first_err: Option<String> = None;
        while remaining > 0 {
            if Instant::now() > deadline {
                return Err("cdp pipeline timed out".into());
            }
            let m = {
                let sock = self.sock.as_mut().ok_or("cdp socket closed")?;
                sock.read().map_err(|e| format!("cdp read pipeline: {e}"))?
            };
            let txt = m.to_text().unwrap_or("");
            if !Self::should_parse_incoming(txt) {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(txt) else {
                continue;
            };
            let Some(rid) = v.get("id").and_then(|x| x.as_i64()) else {
                self.observe_event(&v);
                continue;
            };
            if rid < start_id || rid >= start_id + n as i64 {
                continue;
            }
            let idx = (rid - start_id) as usize;
            if results[idx].is_none() {
                remaining -= 1;
                if let Some(err) = v.get("error") {
                    if first_err.is_none() {
                        first_err = Some(format!("cdp {} error: {err}", calls[idx].0));
                    }
                    results[idx] = Some(Value::Null);
                } else {
                    results[idx] = Some(v.get("result").cloned().unwrap_or(Value::Null));
                }
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        Ok(results.into_iter().map(|o| o.unwrap_or(Value::Null)).collect())
    }

    pub(crate) fn call_pipeline(&mut self, calls: &[(&str, Value)]) -> Result<Vec<Value>, String> {
        match self.call_pipeline_once(calls) {
            Ok(v) => Ok(v),
            Err(e) if self.was_pooled && Self::is_stale_error(&e) => {
                self.reconnect_once()?;
                match self.call_pipeline_once(calls) {
                    Ok(v) => Ok(v),
                    Err(e2) => {
                        self.poisoned = true;
                        invalidate_discovery_cache();
                        Err(e2)
                    }
                }
            }
            Err(e) => {
                if e.contains("cdp send") || e.contains("cdp read") || e.contains("timed out") {
                    self.poisoned = true;
                    invalidate_discovery_cache();
                }
                Err(e)
            }
        }
    }

    pub(crate) fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        match self.call_once(method, &params) {
            Ok(v) => Ok(v),
            Err(e) if self.was_pooled && Self::is_stale_error(&e) => {
                // Stale pooled socket or target session -> transparent 1x reconnect
                self.reconnect_once()?;
                match self.call_once(method, &params) {
                    Ok(v) => Ok(v),
                    Err(e2) => {
                        self.poisoned = true;
                        invalidate_discovery_cache();
                        Err(e2)
                    }
                }
            }
            Err(e) => {
                if e.contains("cdp send") || e.contains("cdp read") || e.contains("timed out") {
                    self.poisoned = true;
                    invalidate_discovery_cache();
                }
                Err(e)
            }
        }
    }

    fn watch_network_idle(&mut self, timeout_ms: u64, idle_ms: u64) -> Result<(usize, usize, Vec<Value>), String> {
        let _ = self.call("Network.enable", json!({}))?;
        let t0 = Instant::now();
        let mut last_change = Instant::now();
        let mut in_flight: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut total_seen = 0usize;
        let mut recent: Vec<Value> = Vec::new();
        let wanted_sid = self.session_id.clone();

        if let Some(ref mut sock) = self.sock {
            let _ = sock.get_mut().set_read_timeout(Some(Duration::from_millis(120)));
        }
        loop {
            if t0.elapsed() >= Duration::from_millis(timeout_ms) {
                break;
            }
            if in_flight.is_empty() && last_change.elapsed() >= Duration::from_millis(idle_ms) {
                break;
            }
            let msg = match self.sock.as_mut() {
                Some(sock) => sock.read(),
                None => break,
            };
            match msg {
                Ok(m) => {
                    if let Ok(v) = serde_json::from_str::<Value>(m.to_text().unwrap_or("")) {
                        if let Some(ref wsid) = wanted_sid {
                            if v.get("sessionId").and_then(|x| x.as_str()) != Some(wsid.as_str()) {
                                continue;
                            }
                        }
                        let method = v.get("method").and_then(|x| x.as_str()).unwrap_or("");
                        let params = &v["params"];
                        match method {
                            "Network.requestWillBeSent" => {
                                if let Some(rid) = params["requestId"].as_str() {
                                    in_flight.insert(rid.to_string());
                                    total_seen += 1;
                                    last_change = Instant::now();
                                    let url_s: String = params["request"]["url"].as_str().unwrap_or("").chars().take(140).collect();
                                    let rtype = params["type"].as_str().unwrap_or("");
                                    if matches!(rtype, "XHR" | "Fetch" | "Document" | "") {
                                        if recent.len() >= 20 { recent.remove(0); }
                                        recent.push(json!({"type": rtype, "url": url_s, "status": "in_flight"}));
                                    }
                                }
                            }
                            "Network.responseReceived" => {
                                let url_s: String = params["response"]["url"].as_str().unwrap_or("").chars().take(140).collect();
                                let status = params["response"]["status"].as_u64().unwrap_or(0);
                                let rtype = params["type"].as_str().unwrap_or("");
                                if matches!(rtype, "XHR" | "Fetch" | "Document") {
                                    if recent.len() >= 20 { recent.remove(0); }
                                    recent.push(json!({"type": rtype, "url": url_s, "status": status}));
                                }
                                last_change = Instant::now();
                            }
                            "Network.loadingFinished" | "Network.loadingFailed" => {
                                if let Some(rid) = params["requestId"].as_str() {
                                    in_flight.remove(rid);
                                    last_change = Instant::now();
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Err(tungstenite::Error::Io(ref e))
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(_) => {
                    self.poisoned = true;
                    break;
                }
            }
        }
        if let Some(ref mut sock) = self.sock {
            let _ = sock.get_mut().set_read_timeout(Some(Duration::from_millis(self.timeout_ms.max(4000))));
        }
        if !self.poisoned {
            let _ = self.call("Network.disable", json!({}));
        }
        Ok((total_seen, in_flight.len(), recent))
    }

    #[allow(dead_code)]
    fn eval_params(&self, expr: &str, return_by_value: bool, await_promise: bool) -> Value {
        if let Some(cid) = self.execution_context_id {
            json!({
                "expression": expr,
                "returnByValue": return_by_value,
                "awaitPromise": await_promise,
                "contextId": cid,
            })
        } else {
            json!({
                "expression": expr,
                "returnByValue": return_by_value,
                "awaitPromise": await_promise,
            })
        }
    }

    fn eval_value_inner(&mut self, expr: &str, await_promise: bool, guarded: bool) -> Result<Value, String> {
        let had_ctx = self.execution_context_id.is_some();
        let r = match self.eval_raw(expr, true, await_promise, guarded) {
            Ok(v) => v,
            Err(e)
                if had_ctx
                    && (e.contains("Cannot find context")
                        || e.contains("Execution context was destroyed")) =>
            {
                self.execution_context_id = None;
                self.eval_raw(expr, true, await_promise, guarded)?
            }
            Err(e) => return Err(e),
        };
        if let Some(ex) = r.get("exceptionDetails") {
            let msg = ex["exception"]["description"]
                .as_str()
                .or_else(|| ex["text"].as_str())
                .unwrap_or("JS exception");
            return Err(format!("JS error: {msg}"));
        }
        Ok(r["result"]["value"].clone())
    }

    fn eval_value(&mut self, expr: &str, await_promise: bool) -> Result<Value, String> {
        self.eval_value_inner(expr, await_promise, false)
    }

    /// Evaluates an expression returning a remote objectId (avoids full DOM.getDocument serialization).
    fn eval_object_id(&mut self, expr: &str) -> Result<Option<String>, String> {
        let r = self.eval_raw(expr, false, false, false)?;
        if let Some(ex) = r.get("exceptionDetails") {
            let msg = ex["exception"]["description"]
                .as_str()
                .or_else(|| ex["text"].as_str())
                .unwrap_or("JS exception");
            return Err(format!("JS error: {msg}"));
        }
        Ok(r["result"]["objectId"].as_str().map(String::from))
    }

    /// Installs the resident `globalThis.__wmcp` v2 helper runtime once per pooled session
    /// (plus `Page.addScriptToEvaluateOnNewDocument` so subsequent navigations stay warm at 0 RTTs).
    /// Bounds setup pipeline timeout to 2,500ms so a mid-navigation renderer swap never stalls
    /// for 12-28s, and reconnects cleanly before fallback evaluation if the pipeline drops a reply.
    fn ensure_helpers(&mut self) -> Result<(), String> {
        if (self.enabled_domains & crate::cdp_pool::DOMAIN_HELPERS) != 0 {
            return Ok(());
        }
        let mut batch: Vec<(&str, Value)> = Vec::with_capacity(4);
        let need_page = (self.enabled_domains & crate::cdp_pool::DOMAIN_PAGE) == 0;
        let need_rt = (self.enabled_domains & crate::cdp_pool::DOMAIN_RUNTIME) == 0;
        if need_page {
            batch.push(("Page.enable", json!({})));
        }
        if need_rt {
            batch.push(("Runtime.enable", json!({})));
        }
        batch.push(("Page.addScriptToEvaluateOnNewDocument", json!({"source": WMCP_HELPERS_JS})));
        batch.push(("Runtime.evaluate", json!({"expression": WMCP_HELPERS_JS, "returnByValue": true})));
        let orig_timeout = self.timeout_ms;
        self.set_socket_timeout(orig_timeout.min(2_500));
        let pipe_res = self.call_pipeline(&batch);
        self.set_socket_timeout(orig_timeout);
        if pipe_res.is_ok() {
            if need_page {
                self.enabled_domains |= crate::cdp_pool::DOMAIN_PAGE;
            }
            if need_rt {
                self.enabled_domains |= crate::cdp_pool::DOMAIN_RUNTIME;
            }
            self.enabled_domains |= crate::cdp_pool::DOMAIN_HELPERS;
            return Ok(());
        }
        // Pipeline timed out or lost a reply during initial tab commit: discard the desynchronized
        // socket and reconnect cleanly before installing helpers.
        if self.poisoned {
            self.poisoned = false;
            self.reconnect_once()?;
            self.set_socket_timeout(orig_timeout);
        }
        self.eval_value(WMCP_HELPERS_JS, false)?;
        self.enabled_domains |= crate::cdp_pool::DOMAIN_HELPERS;
        Ok(())
    }

    /// Evaluates a compact JS expression that uses resident `window.__wmcp` helpers.
    /// Automatically re-installs helpers once if the renderer swapped contexts.
    fn eval_with_helpers(&mut self, expr: &str, await_promise: bool) -> Result<Value, String> {
        self.ensure_helpers()?;
        let v = self.eval_value_inner(expr, await_promise, true)?;
        if v.as_str() == Some("__WMCP_NEED_HELPERS__") {
            self.enabled_domains &= !crate::cdp_pool::DOMAIN_HELPERS;
            self.eval_value(WMCP_HELPERS_JS, false)?;
            self.enabled_domains |= crate::cdp_pool::DOMAIN_HELPERS;
            return self.eval_value(expr, await_promise);
        }
        Ok(v)
    }

    pub(crate) fn close(mut self) {
        if let Some(mut sock) = self.sock.take() {
            if self.poisoned {
                let _ = sock.close(None);
            } else {
                crate::cdp_pool::checkin_session_ctx(
                    self.pool_key.clone(),
                    sock,
                    self.next_id,
                    self.enabled_domains,
                    self.session_id.take(),
                    self.execution_context_id,
                );
            }
        }
    }
}

impl Drop for WsCdp {
    fn drop(&mut self) {
        if let Some(mut sock) = self.sock.take() {
            if self.poisoned {
                let _ = sock.close(None);
            } else {
                crate::cdp_pool::checkin_session_ctx(
                    self.pool_key.clone(),
                    sock,
                    self.next_id,
                    self.enabled_domains,
                    self.session_id.take(),
                    self.execution_context_id,
                );
            }
        }
    }
}

/// Resident V8 helper runtime installed once per pooled session (`globalThis.__wmcp`, v2).
/// Provides:
/// - O(1) `[N]` element lookup via `idMap` + native `document.querySelector` fast path (avoids full-DOM `querySelectorAll('*')`)
/// - Memoized Shadow DOM / same-origin iframe root discovery (`allRoots`)
/// - React/Vue/Workday-safe `setInput` and full pointer/mouse `clickEl`
/// - MutationObserver-based zero-sleep `waitFor` and `waitForOption` promises
/// - Zero-reflow `readPage` and `smartRead` DOM snapshots
pub(crate) const WMCP_HELPERS_JS: &str = r#"(() => {
  if (globalThis.__wmcp && globalThis.__wmcp.v === 2) return 'ok';
  const idMap = new Map();
  const isVis = (el) => {
    if (!el || el.hidden) return false;
    const st = getComputedStyle(el);
    return st.display !== 'none' && st.visibility !== 'hidden';
  };
  function allRoots(startRoot, cache) {
    if (!startRoot && cache && cache.roots) return cache.roots;
    const roots = [];
    const seen = new Set();
    const stack = [startRoot || document];
    while (stack.length && roots.length < 120) {
      const r = stack.pop();
      if (!r || seen.has(r)) continue;
      seen.add(r);
      roots.push(r);
      let els = [];
      try { els = r.querySelectorAll('*'); } catch (_) {}
      for (const el of els) {
        if (el.shadowRoot && !seen.has(el.shadowRoot)) stack.push(el.shadowRoot);
        if (el.tagName === 'IFRAME') {
          try {
            if (el.contentDocument && !seen.has(el.contentDocument)) stack.push(el.contentDocument);
          } catch (_) {}
        }
      }
    }
    if (!startRoot && cache) cache.roots = roots;
    return roots;
  }
  function queryAll(selector, cache) {
    const out = [];
    for (const r of allRoots(null, cache)) {
      try { for (const el of r.querySelectorAll(selector)) out.push(el); } catch (_) {}
    }
    return out;
  }
  function matchInRoot(r, needle, preferInput) {
    if (preferInput) {
      let lbls = [];
      try { lbls = r.querySelectorAll('label'); } catch (_) {}
      for (const lbl of lbls) {
        const lt = (lbl.innerText || lbl.textContent || '').trim().toLowerCase();
        if (lt && (lt === needle || lt.includes(needle))) {
          if (lbl.htmlFor) {
            const inp = (r.getElementById ? r.getElementById(lbl.htmlFor) : null)
              || r.querySelector(`[id="${CSS.escape(lbl.htmlFor)}"]`);
            if (inp) return { el: inp, score: lt === needle ? 100 : 80 };
          }
          const nested = lbl.querySelector('input,textarea,select,[role="combobox"]');
          if (nested) return { el: nested, score: lt === needle ? 100 : 80 };
        }
      }
    }
    const pool = preferInput
      ? 'input,textarea,select,[contenteditable="true"],[contenteditable=""],[role="textbox"],[role="combobox"]'
      : 'a,button,input,select,textarea,summary,[role="button"],[role="link"],[role="tab"],[role="checkbox"],[role="radio"],[role="option"],[role="menuitem"],[onclick],[tabindex]:not([tabindex="-1"]),label';
    let best = null, bestScore = 0;
    let nodes = [];
    try { nodes = r.querySelectorAll(pool); } catch (_) {}
    for (const el of nodes) {
      if (!isVis(el)) continue;
      const cands = [
        el.getAttribute('aria-label'),
        el.getAttribute('placeholder'),
        el.getAttribute('name'),
        el.id,
        el.innerText,
        el.textContent,
        el.value,
        el.title,
      ];
      const inChrome = Boolean(el.closest && el.closest('nav,header,footer,[role="navigation"],[role="banner"],[role="contentinfo"],#globalnav,.globalnav'));
      const contentBonus = inChrome ? 0 : 10;
      for (const raw of cands) {
        if (!raw) continue;
        const c = String(raw).trim().toLowerCase();
        if (!c) continue;
        let sc = 0;
        if (c === needle) sc = 100 + contentBonus;
        else if (c.startsWith(needle)) sc = 70 + contentBonus;
        else if (c.includes(needle)) sc = 40 + contentBonus;
        if (sc > bestScore) { bestScore = sc; best = el; if (sc >= 110) return { el: best, score: sc }; }
      }
    }
    return { el: best, score: bestScore };
  }
  function find(sel, textOrLabel, preferInput, cache) {
    if (sel) {
      const trimmed = sel.trim();
      const m = /^\[(\d+)\]$/.exec(trimmed);
      if (m) {
        const hit = idMap.get(m[1]);
        if (hit && hit.isConnected) return hit;
        const attrSel = `[data-wmcp-id="${m[1]}"]`;
        try {
          const el = document.querySelector(attrSel);
          if (el) { idMap.set(m[1], el); return el; }
        } catch (_) {}
        for (const r of allRoots(null, cache)) {
          if (r === document) continue;
          try { const el = r.querySelector(attrSel); if (el) { idMap.set(m[1], el); return el; } } catch (_) {}
        }
      } else {
        try {
          const el = document.querySelector(trimmed);
          if (el) return el;
        } catch (_) {}
        for (const r of allRoots(null, cache)) {
          if (r === document) continue;
          try { const el = r.querySelector(trimmed); if (el) return el; } catch (_) {}
        }
      }
    }
    const needle = (textOrLabel || sel || '').trim().toLowerCase();
    if (!needle) return null;
    let best = matchInRoot(document, needle, preferInput);
    if (best.score >= 110) return best.el;
    for (const r of allRoots(null, cache)) {
      if (r === document) continue;
      const cand = matchInRoot(r, needle, preferInput);
      if (cand.score > best.score) {
        best = cand;
        if (best.score >= 110) return best.el;
      }
    }
    return best.el;
  }
  function setInput(el, sVal) {
    const tag = el.tagName.toLowerCase();
    el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
    el.focus();
    if (el.isContentEditable) {
      el.textContent = sVal;
    } else {
      const prev = el.value;
      const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
      const proto = tag === 'textarea' ? win.HTMLTextAreaElement.prototype : win.HTMLInputElement.prototype;
      const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
      if (setter) setter.call(el, sVal); else el.value = sVal;
      try { if (el._valueTracker && typeof el._valueTracker.setValue === 'function') el._valueTracker.setValue(prev); } catch (_) {}
    }
    el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
    el.dispatchEvent(new Event('change', { bubbles: true, composed: true }));
  }
  function clickEl(el) {
    try { el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' }); } catch (_) {
      try { el.scrollIntoView(true); } catch (_) {}
    }
    const r = el.getBoundingClientRect();
    const cx = r.left + r.width / 2, cy = r.top + r.height / 2;
    if (el.focus) { try { el.focus({ preventScroll: true }); } catch (_) {} }
    const view = (el.ownerDocument && el.ownerDocument.defaultView) || window;
    const opts = { bubbles: true, cancelable: true, composed: true, view, clientX: cx, clientY: cy, button: 0, buttons: 1 };
    try { el.dispatchEvent(new PointerEvent('pointerdown', opts)); } catch (_) {}
    try { el.dispatchEvent(new MouseEvent('mousedown', opts)); } catch (_) {}
    const upOpts = Object.assign({}, opts, { buttons: 0 });
    try { el.dispatchEvent(new PointerEvent('pointerup', upOpts)); } catch (_) {}
    try { el.dispatchEvent(new MouseEvent('mouseup', upOpts)); } catch (_) {}
    el.click();
    return { x: cx, y: cy, desc: (el.tagName.toLowerCase() + ' ' + (el.innerText || el.value || el.getAttribute('aria-label') || '').trim()).slice(0, 80) };
  }
  function waitFor(sel, txt, timeoutMs, deepFind) {
    const txtLow = (txt || '').toLowerCase();
    const check = () => {
      if (sel) {
        let el = null;
        if (deepFind) {
          el = find(sel, '', false);
        } else {
          const m = /^\[(\d+)\]$/.exec(sel.trim());
          if (m) {
            const hit = idMap.get(m[1]);
            el = (hit && hit.isConnected) ? hit : document.querySelector(`[data-wmcp-id="${m[1]}"]`);
          } else {
            try { el = document.querySelector(sel); } catch (_) {}
          }
          if (!el) el = find(sel, '', false);
        }
        if (el && isVis(el)) return true;
      }
      if (txtLow && document.body && (document.body.innerText || '').toLowerCase().includes(txtLow)) return true;
      return false;
    };
    const t0 = performance.now();
    if (check()) return Promise.resolve({ ok: true, elapsed_ms: 0 });
    return new Promise((resolve) => {
      let done = false;
      let obs = null;
      let timer = null;
      let fallback = null;
      const finish = (ok) => {
        if (done) return;
        done = true;
        if (obs) try { obs.disconnect(); } catch (_) {}
        if (timer) clearTimeout(timer);
        if (fallback) clearInterval(fallback);
        resolve({ ok, elapsed_ms: Math.round(performance.now() - t0) });
      };
      const probe = () => { if (check()) finish(true); };
      try {
        obs = new MutationObserver(probe);
        obs.observe(document.documentElement || document, {
          childList: true,
          subtree: true,
          attributes: true,
          characterData: true,
        });
      } catch (_) {}
      fallback = setInterval(probe, 250);
      timer = setTimeout(() => finish(check()), timeoutMs);
    });
  }
  function waitForOption(want, timeoutMs, cache) {
    const findOpt = () => {
      const opts = queryAll('[role="option"],[data-option-value],li[role="menuitem"]', cache);
      return opts.find(o => {
        const t = (o.innerText || o.textContent || '').trim().toLowerCase();
        return t === want || t.includes(want);
      }) || null;
    };
    const immediate = findOpt();
    if (immediate) return Promise.resolve(immediate);
    return new Promise((resolve) => {
      let done = false;
      let obs = null;
      let timer = null;
      const finish = (el) => {
        if (done) return;
        done = true;
        if (obs) try { obs.disconnect(); } catch (_) {}
        if (timer) clearTimeout(timer);
        resolve(el);
      };
      const probe = () => {
        if (cache) cache.roots = null;
        const hit = findOpt();
        if (hit) finish(hit);
      };
      try {
        obs = new MutationObserver(probe);
        obs.observe(document.documentElement || document, { childList: true, subtree: true, attributes: true });
      } catch (_) {}
      timer = setTimeout(() => finish(findOpt()), timeoutMs || 500);
    });
  }
  function readPage() {
    const title = document.title || '';
    const url = location.href || '';
    const labelFor = new Map();
    for (const l of document.querySelectorAll('label[for]')) {
      const f = l.getAttribute('for');
      if (f && !labelFor.has(f)) labelFor.set(f, (l.innerText || l.textContent || '').trim());
    }
    const sel = 'a[href],button,input,select,textarea,summary,[role="button"],[role="link"],[role="checkbox"],[role="radio"],[role="tab"],[role="combobox"],[role="textbox"],[contenteditable="true"],[contenteditable=""]';
    const matched = [];
    const fields = [];
    const seenRead = new Set();
    const readNodes = [];
    for (const root of allRoots(null, {})) {
      try {
        for (const el of root.querySelectorAll(sel)) {
          if (!seenRead.has(el)) { seenRead.add(el); readNodes.push(el); }
        }
      } catch (_) {}
    }
    for (const el of readNodes) {
      const isFile = el.tagName === 'INPUT' && el.type === 'file';
      if (!isFile) {
        const st = getComputedStyle(el);
        if (st.display === 'none' || st.visibility === 'hidden') continue;
        const r = el.getBoundingClientRect();
        if (r.width < 1 || r.height < 1) continue;
      }
      const idx = matched.length;
      const tag = el.tagName.toLowerCase();
      const typ = tag === 'input' ? (el.type || 'text') : (el.getAttribute('role') || tag);
      let lbl = el.getAttribute('aria-label') || '';
      if (!lbl && el.id && labelFor.has(el.id)) lbl = labelFor.get(el.id);
      if (!lbl) {
        const p = el.closest('label');
        if (p) lbl = (p.innerText || p.textContent || '').trim();
      }
      const text = (lbl || el.innerText || el.placeholder || el.name || el.title || '').trim().replace(/\s+/g, ' ').slice(0, 100);
      let extra = '';
      if (tag === 'input' && (el.type === 'checkbox' || el.type === 'radio')) {
        extra = el.checked ? ' checked=true' : ' checked=false';
      } else if (tag === 'input' || tag === 'textarea') {
        if (el.value) extra = ` value=${JSON.stringify(String(el.value).slice(0, 60))}`;
        if (el.required) extra += ' required';
      } else if (tag === 'select') {
        const opts = Array.from(el.options).slice(0, 12).map(o => (o.selected ? '*' : '') + (o.text || o.value).trim());
        extra = ` options=[${opts.join(', ')}]`;
      } else if (tag === 'a' && el.href) {
        extra = ` href=${el.href.slice(0, 80)}`;
      }
      const nameAttr = el.name ? ` name=${el.name}` : '';
      const idAttr = el.id ? ` #${el.id}` : '';
      matched.push(el);
      fields.push(`[${idx}] <${tag}:${typ}>${idAttr}${nameAttr} "${text}"${extra}`);
      if (matched.length >= 250) break;
    }
    for (const old of document.querySelectorAll('[data-wmcp-id]')) old.removeAttribute('data-wmcp-id');
    idMap.clear();
    for (let i = 0; i < matched.length; i++) {
      const k = String(i);
      matched[i].setAttribute('data-wmcp-id', k);
      idMap.set(k, matched[i]);
    }
    const rawText = (document.body ? document.body.innerText : '').replace(/\n{3,}/g, '\n\n').trim();
    return JSON.stringify({
      title,
      url,
      text: rawText.slice(0, 8000),
      truncated: rawText.length > 8000,
      fields,
    });
  }
  function smartRead(compact) {
    const maxText = compact ? 900 : 1800;
    const btnLim = compact ? 8 : 12;
    const pw = document.querySelector('input[type="password"]');
    const email = document.querySelector('input[type="email"], input[autocomplete="username"], input[name*="user" i], input[name*="email" i]');
    let pwAutofilled = false;
    try { pwAutofilled = Boolean(pw && (pw.matches(':-webkit-autofill') || (pw.value && pw.value.length > 0))); } catch (_) {}
    const isBtnVis = (el) => {
      if (!el || el.hidden) return false;
      const st = getComputedStyle(el);
      if (st.display === 'none' || st.visibility === 'hidden' || st.opacity === '0') return false;
      const r = el.getBoundingClientRect();
      return r.width > 0 && r.height > 0;
    };
    const btns = Array.from(document.querySelectorAll('button, input[type="submit"], a[role="button"]'))
      .filter(isBtnVis)
      .slice(0, btnLim)
      .map(b => (b.innerText || b.value || b.getAttribute('aria-label') || '').trim().replace(/\s+/g, ' '))
      .filter(Boolean);
    const alerts = Array.from(document.querySelectorAll('[role="alert"], [role="dialog"], .modal, .a-alert-content'))
      .filter(isBtnVis)
      .slice(0, 4)
      .map(el => (el.innerText || '').trim().replace(/\s+/g, ' ').slice(0, 140))
      .filter(Boolean);
    let text = '';
    if (compact) {
      const root = document.querySelector('main, article, [role="main"], #dp, #search') || document.body;
      if (root) {
        const skip = new Set(['SCRIPT','STYLE','NOSCRIPT','SVG','NAV','FOOTER','ASIDE']);
        const w = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
          acceptNode(n) {
            let p = n.parentElement;
            while (p && p !== root) {
              if (skip.has(p.tagName) || p.hidden || p.getAttribute('aria-hidden') === 'true') return NodeFilter.FILTER_REJECT;
              const ps = getComputedStyle(p);
              if (ps.display === 'none' || ps.visibility === 'hidden') return NodeFilter.FILTER_REJECT;
              p = p.parentElement;
            }
            return n.nodeValue && n.nodeValue.trim() ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_SKIP;
          }
        });
        const parts = [];
        let len = 0;
        while (w.nextNode() && len < maxText + 80) {
          const chunk = w.currentNode.nodeValue.replace(/\s+/g, ' ').trim();
          if (chunk) { parts.push(chunk); len += chunk.length + 1; }
        }
        text = parts.join(' ').slice(0, maxText);
      }
    } else {
      text = (document.body?.innerText || '').replace(/\s+/g, ' ').trim().slice(0, maxText);
    }
    const prices = Array.from(new Set((text.match(/\$\d[\d,]*(?:\.\d{2})?/g) || []))).slice(0, 8);
    return JSON.stringify({
      title: document.title,
      url: location.href,
      has_login_form: Boolean(pw || (email && /sign\s*in|log\s*in/i.test(text))),
      password_autofilled: pwAutofilled,
      buttons: btns,
      alerts: alerts,
      prices: prices,
      text_preview: text
    });
  }
  async function formFill(spec, cache) {
    const c = cache || {};
    const report = [];
    let okCount = 0, failCount = 0;
    for (const [k, rawVal] of Object.entries(spec)) {
      const el = find(k, k, true, c);
      if (!el) {
        report.push({ key: k, ok: false, reason: 'field not found' });
        failCount++;
        continue;
      }
      el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
      const tag = el.tagName.toLowerCase();
      const role = (el.getAttribute('role') || '').toLowerCase();
      if (role === 'combobox' || el.getAttribute('aria-haspopup') === 'listbox') {
        const want = String(rawVal).trim().toLowerCase();
        el.focus();
        el.click();
        if (tag === 'input') setInput(el, String(rawVal));
        const match = await waitForOption(want, 500, c);
        if (match) {
          match.click();
          const rb = (el.value !== undefined && el.value !== '') ? el.value : (el.textContent || match.textContent || '').trim();
          report.push({ key: k, ok: true, kind: 'combobox', type: (el.type || tag).toLowerCase(), required: Boolean(el.required || el.getAttribute('aria-required') === 'true'), readback: rb });
          okCount++;
        } else if (tag === 'input' && el.value === String(rawVal)) {
          report.push({ key: k, ok: true, kind: 'combobox', type: (el.type || tag).toLowerCase(), required: Boolean(el.required || el.getAttribute('aria-required') === 'true'), readback: el.value });
          okCount++;
        } else {
          report.push({ key: k, ok: false, kind: 'combobox', type: (el.type || tag).toLowerCase(), reason: 'combobox option not found: ' + rawVal });
          failCount++;
        }
      } else if (tag === 'select') {
        const want = String(rawVal).trim().toLowerCase();
        const opt = Array.from(el.options).find(o => o.value.toLowerCase() === want || o.text.trim().toLowerCase() === want || o.text.trim().toLowerCase().includes(want));
        if (!opt) {
          report.push({ key: k, ok: false, kind: 'select', type: 'select', reason: 'option not found: ' + rawVal });
          failCount++;
          continue;
        }
        el.value = opt.value;
        el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
        el.dispatchEvent(new Event('change', { bubbles: true, composed: true }));
        report.push({ key: k, ok: true, kind: 'select', type: 'select', required: Boolean(el.required || el.getAttribute('aria-required') === 'true'), readback: opt.text.trim() });
        okCount++;
      } else if (tag === 'input' && (el.type === 'checkbox' || el.type === 'radio')) {
        const want = rawVal === true || String(rawVal).toLowerCase() === 'true' || String(rawVal) === '1';
        if (Boolean(el.checked) !== want) el.click();
        if (Boolean(el.checked) !== want) {
          el.checked = want;
          el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
          el.dispatchEvent(new Event('change', { bubbles: true, composed: true }));
        }
        const matched = Boolean(el.checked) === want;
        report.push({ key: k, ok: matched, kind: 'check', type: (el.type || 'checkbox').toLowerCase(), required: Boolean(el.required || el.getAttribute('aria-required') === 'true'), readback: String(el.checked) });
        if (matched) okCount++; else failCount++;
      } else {
        const sVal = String(rawVal);
        setInput(el, sVal);
        let rb = el.isContentEditable ? el.textContent : el.value;
        if (rb !== sVal) {
          await new Promise(r => requestAnimationFrame(r));
          setInput(el, sVal);
          el.dispatchEvent(new Event('blur', { bubbles: true, composed: true }));
          rb = el.isContentEditable ? el.textContent : el.value;
        }
        const matched = rb === sVal;
        report.push({ key: k, ok: matched, kind: 'text', type: (el.type || tag).toLowerCase(), required: Boolean(el.required || el.getAttribute('aria-required') === 'true'), readback: rb, reason: matched ? '' : 'readback mismatch' });
        if (matched) okCount++; else failCount++;
      }
    }
    const missingRequired = [];
    for (const el of queryAll('input[required],select[required],textarea[required],[aria-required="true"]', c)) {
      if (el.type === 'hidden') continue;
      if (!isVis(el)) continue;
      const empty = (el.type === 'checkbox' || el.type === 'radio')
        ? !el.checked
        : !((el.value !== undefined && el.value !== null ? String(el.value) : '') || el.textContent || '').trim();
      if (empty) {
        missingRequired.push(el.getAttribute('aria-label') || el.name || el.id || el.placeholder || 'unnamed-required');
      }
    }
    return { okCount, failCount, report, missingRequired };
  }
  function compactDigest(maxItems, maxChars) {
    const lim = maxItems || 15;
    const charCap = maxChars || 1200;
    const title = (document.title || '').trim();
    const url = location.href || '';
    const sel = 'button,input,select,textarea,a[href],summary,[role="button"],[role="link"],[role="tab"],[role="combobox"],[role="textbox"],[role="checkbox"],[role="radio"],[tabindex]:not([tabindex="-1"])';
    const primary = [];
    const secondary = [];
    const seen = new Set();
    const roots = allRoots(null, {});
    for (const root of roots) {
      let els = [];
      try { els = root.querySelectorAll(sel); } catch (_) {}
      for (const el of els) {
        if (seen.has(el)) continue;
        seen.add(el);
        const tag = el.tagName.toLowerCase();
        if (tag === 'input' && el.type === 'hidden') continue;
        if (!isVis(el)) continue;
        const r = el.getBoundingClientRect();
        if (r.width < 2 || r.height < 2) continue;
        const lbl = (el.getAttribute('aria-label') || el.innerText || el.textContent || el.placeholder || el.value || el.name || el.title || '').trim().replace(/\s+/g, ' ').slice(0, 72);
        if (!lbl && tag !== 'input' && tag !== 'textarea' && tag !== 'select') continue;
        const inChrome = Boolean(el.closest && el.closest('nav,header,footer,[role="navigation"],[role="banner"],[role="contentinfo"],#globalnav,.globalnav'));
        const isAction = tag === 'button' || tag === 'input' || tag === 'textarea' || tag === 'select' || el.getAttribute('role') === 'button' || el.getAttribute('role') === 'combobox';
        const entry = { el, tag, typ: tag === 'input' ? (el.type || 'text') : (el.getAttribute('role') || tag), lbl };
        if (!inChrome && (isAction || primary.length < lim)) primary.push(entry);
        else secondary.push(entry);
        if (primary.length >= lim * 3 && secondary.length >= lim) break;
      }
    }
    const chosen = primary.concat(secondary).slice(0, lim);
    for (const old of document.querySelectorAll('[data-wmcp-id]')) old.removeAttribute('data-wmcp-id');
    idMap.clear();
    const lines = [`[page_digest] ${title} (${url})`];
    let used = lines[0].length;
    for (let i = 0; i < chosen.length; i++) {
      const it = chosen[i];
      const k = String(i);
      try { it.el.setAttribute('data-wmcp-id', k); } catch (_) {}
      idMap.set(k, it.el);
      const kind = it.tag === it.typ ? it.tag : `${it.tag}:${it.typ}`;
      const line = `[${i}] <${kind}> "${it.lbl}"`;
      if (used + 1 + line.length > charCap) break;
      lines.push(line);
      used += 1 + line.length;
    }
    return lines.join('\n').slice(0, charCap);
  }
  function waitForChange(sel, filterText, timeoutMs, debounceMs) {
    const t0 = performance.now();
    const want = (filterText || '').trim().toLowerCase();
    const settle = debounceMs || 250;
    const collectLines = () => {
      const out = [];
      const pushText = (txt) => {
        if (!txt) return;
        for (const raw of String(txt).split(/\r?\n/)) {
          const line = raw.replace(/\s+/g, ' ').trim();
          if (line.length >= 2) out.push(line);
        }
      };
      if (sel) {
        const el = find(sel, '', false);
        if (el) pushText(el.innerText || el.textContent || '');
      } else {
        for (const r of allRoots(null, {})) {
          if (r === document) pushText(document.body ? (document.body.innerText || '') : '');
          else if (r.body) pushText(r.body.innerText || r.body.textContent || '');
          else pushText(r.textContent || '');
        }
      }
      return out;
    };
    const baseCounts = new Map();
    for (const l of collectLines()) baseCounts.set(l, (baseCounts.get(l) || 0) + 1);
    const computeAdded = () => {
      const rem = new Map(baseCounts);
      const added = [];
      for (const l of collectLines()) {
        const c = rem.get(l) || 0;
        if (c > 0) rem.set(l, c - 1);
        else added.push(l);
      }
      return added.join('\n').trim();
    };
    return new Promise((resolve) => {
      let done = false;
      const observers = [];
      let timer = null;
      let debounce = null;
      let fallback = null;
      const finish = (ok) => {
        if (done) return;
        done = true;
        for (const o of observers) { try { o.disconnect(); } catch (_) {} }
        if (timer) clearTimeout(timer);
        if (debounce) clearTimeout(debounce);
        if (fallback) clearInterval(fallback);
        const added = computeAdded().slice(0, 1800);
        resolve({ ok, elapsed_ms: Math.round(performance.now() - t0), added, digest: compactDigest(15, 1200) });
      };
      const probe = () => {
        const added = computeAdded();
        if (added.length >= 6 && (!want || added.toLowerCase().includes(want))) {
          if (debounce) clearTimeout(debounce);
          debounce = setTimeout(() => finish(true), settle);
        }
      };
      const attach = (node) => {
        if (!node) return;
        try {
          const o = new MutationObserver(probe);
          o.observe(node, { childList: true, subtree: true, characterData: true });
          observers.push(o);
        } catch (_) {}
      };
      if (sel) {
        const target = find(sel, '', false);
        attach(target || document.documentElement || document);
      } else {
        for (const r of allRoots(null, {})) {
          attach(r === document ? (document.documentElement || document) : (r.documentElement || r));
        }
      }
      fallback = setInterval(probe, 400);
      timer = setTimeout(() => {
        const added = computeAdded();
        finish(added.length >= 6 && (!want || added.toLowerCase().includes(want)));
      }, timeoutMs || 60000);
    });
  }
  globalThis.__wmcp = { v: 2, idMap, isVis, allRoots, queryAll, find, setInput, clickEl, waitFor, waitForOption, waitForChange, readPage, smartRead, compactDigest, formFill };
  return 'ok';
})()"#;

/// Builds a single-RTT fused JS payload for `burst` when all steps are JS-executable
/// (`click`, `fill`, `select`, `check`, `wait_for`, `eval`, `read`, `smart_read`, `form_fill`).
/// Returns `Some((js_expr, is_async, extra_wait_ms))` or `None` if any step is unsupported.
pub(crate) fn build_fused_burst_js(steps: &[Value]) -> Option<(String, bool, u64)> {
    if steps.is_empty() {
        return None;
    }
    let mut is_async = false;
    let mut extra_wait_ms = 0u64;
    for stp in steps {
        let act = stp.get("action").and_then(|v| v.as_str()).unwrap_or("");
        match act {
            "click" | "fill" | "select" | "check" | "eval" | "read" | "smart_read" => {}
            "wait_for" => {
                is_async = true;
                let sel = stp.get("selector").and_then(|v| v.as_str()).unwrap_or("");
                let txt = stp.get("label").or_else(|| stp.get("text")).and_then(|v| v.as_str()).unwrap_or("");
                let is_change = is_wait_for_change_mode(sel, txt);
                let max_ms = resolve_wait_for_timeout_ms(stp, is_change);
                extra_wait_ms = extra_wait_ms.saturating_add(max_ms);
            }
            "form_fill" => {
                is_async = true;
                extra_wait_ms = extra_wait_ms.saturating_add(2000);
            }
            _ => return None,
        }
    }

    let mut body = String::with_capacity(128 + steps.len() * 320);
    body.push_str(if is_async {
        "(async () => {\nconst __w = globalThis.__wmcp; const __c = {}; const __out = [];\n"
    } else {
        "(() => {\nconst __w = globalThis.__wmcp; const __c = {}; const __out = [];\n"
    });

    for (i, stp) in steps.iter().enumerate() {
        let act = stp.get("action").and_then(|v| v.as_str()).unwrap_or("");
        let sel = stp.get("selector").and_then(|v| v.as_str()).unwrap_or("");
        let txt = stp
            .get("label")
            .or_else(|| stp.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let val = stp
            .get("value")
            .or_else(|| stp.get("option"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let sel_j = serde_json::to_string(sel).unwrap();
        let txt_j = serde_json::to_string(txt).unwrap();
        let val_j = serde_json::to_string(val).unwrap();
        body.push_str("{ const __t0 = performance.now(); try {\n");
        match act {
            "click" => {
                let _ = write!(
                    body,
                    "const el = __w.find({sel_j}, {txt_j}, false, __c);\n                     if (!el) {{ __out.push({{i:{i}, act:'click', ok:false, ms:Math.round(performance.now()-__t0), msg:JSON.stringify({{ok:false, err:'not found'}})}}); return JSON.stringify(__out); }}\n                     else {{ __w.clickEl(el); __c.roots = null;\n                     __out.push({{i:{i}, act:'click', ok:true, ms:Math.round(performance.now()-__t0), msg:JSON.stringify({{ok:true, tag:el.tagName}})}}); }}\n"
                );
            }
            "fill" => {
                let _ = write!(
                    body,
                    "const el = __w.find({sel_j}, {txt_j}, true, __c);\n                     if (!el) {{ __out.push({{i:{i}, act:'fill', ok:false, ms:Math.round(performance.now()-__t0), msg:JSON.stringify({{ok:false, err:'not found'}})}}); return JSON.stringify(__out); }}\n                     else {{ __w.setInput(el, {val_j});\n                     const __len = el.isContentEditable ? String(el.textContent||'').length : String(el.value||'').length;\n                     __out.push({{i:{i}, act:'fill', ok:true, ms:Math.round(performance.now()-__t0), msg:JSON.stringify({{ok:true, len:__len}})}}); }}\n"
                );
            }
            "select" => {
                let _ = write!(
                    body,
                    "const el = __w.find({sel_j}, {txt_j}, true, __c);\n                     if (!el || el.tagName !== 'SELECT') {{ __out.push({{i:{i}, act:'select', ok:false, ms:Math.round(performance.now()-__t0), msg:JSON.stringify({{ok:false, err:'no <select> matched'}})}}); return JSON.stringify(__out); }}\n                     else {{ const want = {val_j}.trim().toLowerCase();\n                     const opt = Array.from(el.options).find(o => o.value.toLowerCase() === want || o.text.trim().toLowerCase() === want || o.text.trim().toLowerCase().includes(want));\n                     if (!opt) {{ __out.push({{i:{i}, act:'select', ok:false, ms:Math.round(performance.now()-__t0), msg:JSON.stringify({{ok:false, err:'option not found'}})}}); return JSON.stringify(__out); }}\n                     else {{ el.value = opt.value; el.dispatchEvent(new Event('input', {{bubbles:true, composed:true}})); el.dispatchEvent(new Event('change', {{bubbles:true, composed:true}}));\n                     __out.push({{i:{i}, act:'select', ok:true, ms:Math.round(performance.now()-__t0), msg:JSON.stringify({{ok:true, selected:opt.text.trim(), value:opt.value}})}}); }} }}\n"
                );
            }
            "check" => {
                let chk = if stp.get("checked").and_then(|v| v.as_bool()).unwrap_or(true) {
                    "true"
                } else {
                    "false"
                };
                let _ = write!(
                    body,
                    "const el = __w.find({sel_j}, {txt_j}, true, __c);\n                     if (!el) {{ __out.push({{i:{i}, act:'check', ok:false, ms:Math.round(performance.now()-__t0), msg:JSON.stringify({{ok:false, err:'not found'}})}}); return JSON.stringify(__out); }}\n                     else {{ if (Boolean(el.checked) !== {chk}) {{ el.checked = {chk}; el.dispatchEvent(new Event('input', {{bubbles:true, composed:true}})); el.dispatchEvent(new Event('change', {{bubbles:true, composed:true}})); }}\n                     __out.push({{i:{i}, act:'check', ok:true, ms:Math.round(performance.now()-__t0), msg:JSON.stringify({{ok:true, checked:Boolean(el.checked)}})}}); }}\n"
                );
            }
            "wait_for" => {
                let is_change = is_wait_for_change_mode(sel, txt);
                let max_ms = resolve_wait_for_timeout_ms(stp, is_change);
                if is_change {
                    let t_trim = txt.trim();
                    let tl = t_trim.to_ascii_lowercase();
                    let filter = if tl.starts_with("new:") {
                        t_trim[4..].trim()
                    } else if tl.starts_with("change:") {
                        t_trim[7..].trim()
                    } else {
                        ""
                    };
                    let filter_j = serde_json::to_string(filter).unwrap();
                    let _ = write!(
                        body,
                        "const __wr = await __w.waitForChange({sel_j}, {filter_j}, {max_ms}, 250);\n                     __c.roots = null;\n                     if (__wr.ok) {{ __out.push({{i:{i}, act:'wait_for', ok:true, ms:Math.round(performance.now()-__t0), msg:'new content in ' + __wr.elapsed_ms + 'ms\\n[new_text]\\n' + (__wr.added || '')}}); }}\n                     else {{ __out.push({{i:{i}, act:'wait_for', ok:false, ms:Math.round(performance.now()-__t0), msg:'wait_for change timed out after {max_ms}ms'}}); return JSON.stringify(__out); }}\n"
                    );
                } else {
                    let _ = write!(
                        body,
                        "const __wr = await __w.waitFor({sel_j}, {txt_j}, {max_ms}, true);\n                     __c.roots = null;\n                     if (__wr.ok) {{ __out.push({{i:{i}, act:'wait_for', ok:true, ms:Math.round(performance.now()-__t0), msg:'found in ' + __wr.elapsed_ms + 'ms'}}); }}\n                     else {{ __out.push({{i:{i}, act:'wait_for', ok:false, ms:Math.round(performance.now()-__t0), msg:'wait_for timed out after {max_ms}ms'}}); return JSON.stringify(__out); }}\n"
                    );
                }
            }
            "form_fill" => {
                let fields_j = serde_json::to_string(stp.get("fields").unwrap_or(&json!({}))).unwrap();
                let _ = write!(
                    body,
                    "const __fr = await __w.formFill({fields_j}, __c);\n                     __out.push({{i:{i}, act:'form_fill', ok:__fr.failCount === 0, ms:Math.round(performance.now()-__t0), msg:JSON.stringify({{okCount:__fr.okCount, failCount:__fr.failCount, missing:__fr.missingRequired.length}})}});\n                     if (__fr.failCount > 0) return JSON.stringify(__out);\n"
                );
            }
            "read" => {
                let _ = write!(
                    body,
                    "__out.push({{i:{i}, act:'read', ok:true, ms:Math.round(performance.now()-__t0), msg:__w.readPage()}});\n"
                );
            }
            "smart_read" => {
                let compact = if stp.get("compact").and_then(|v| v.as_bool()).unwrap_or(true) { "true" } else { "false" };
                let _ = write!(
                    body,
                    "__out.push({{i:{i}, act:'smart_read', ok:true, ms:Math.round(performance.now()-__t0), msg:__w.smartRead({compact})}});\n"
                );
            }
            "eval" => {
                let js_expr = stp.get("js").or_else(|| stp.get("script")).and_then(|v| v.as_str()).unwrap_or("null");
                let _ = write!(
                    body,
                    "const __r = ({js_expr});\n                     const __s = typeof __r === 'string' ? __r : JSON.stringify(__r);\n                     __out.push({{i:{i}, act:'eval', ok:true, ms:Math.round(performance.now()-__t0), msg:__s ?? 'null'}});\n"
                );
            }
            _ => return None,
        }
        let _ = write!(
            body,
            "}} catch (__e) {{ __out.push({{i:{i}, act:'{act}', ok:false, ms:Math.round(performance.now()-__t0), msg:String(__e)}}); return JSON.stringify(__out); }} }}\n"
        );
    }
    body.push_str("return JSON.stringify(__out);\n})()");
    Some((body, is_async, extra_wait_ms))
}


static AGENT_OPENED_TABS: std::sync::OnceLock<std::sync::Mutex<Vec<String>>> = std::sync::OnceLock::new();


static DOM_SNAPSHOTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, String>>> = std::sync::OnceLock::new();
static AX_SNAPSHOTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, String>>> = std::sync::OnceLock::new();

pub(crate) fn compact_ax_nodes(nodes: &[Value], max_nodes: usize) -> String {
    let mut lines = Vec::new();
    let mut idx = 0usize;
    for n in nodes {
        if lines.len() >= max_nodes {
            break;
        }
        if n["ignored"].as_bool().unwrap_or(false) {
            continue;
        }
        let role = n["role"]["value"].as_str().unwrap_or("");
        if role.is_empty() || matches!(role, "none" | "generic" | "InlineTextBox" | "LineBreak" | "RootWebArea") {
            continue;
        }
        let name = n["name"]["value"].as_str().unwrap_or("").trim();
        let val = n["value"]["value"].as_str().unwrap_or("").trim();
        let is_interactive = matches!(
            role,
            "button" | "link" | "textbox" | "searchbox" | "combobox" | "checkbox" | "radio"
                | "switch" | "tab" | "menuitem" | "option" | "slider" | "spinbutton" | "heading"
                | "alert" | "dialog" | "status"
        );
        if !is_interactive && name.is_empty() && val.is_empty() {
            continue;
        }
        if role == "StaticText" && name.len() < 3 {
            continue;
        }
        idx += 1;
        let clean_name: String = name.replace(['\r', '\n'], " ").chars().take(120).collect();
        let mut line = format!("[e{idx}] {role}");
        if !clean_name.is_empty() {
            line.push_str(&format!(" \"{clean_name}\""));
        }
        if !val.is_empty() {
            let clean_val: String = val.replace(['\r', '\n'], " ").chars().take(80).collect();
            line.push_str(&format!(" val=\"{clean_val}\""));
        }
        if let Some(bid) = n["backendDOMNodeId"].as_i64() {
            if is_interactive {
                line.push_str(&format!(" (node={bid})"));
            }
        }
        lines.push(line);
    }
    lines.join("\n")
}

pub(crate) fn redact_cookies_summary(cookies: &[Value], domain_filter: Option<&str>) -> Vec<Value> {
    let df = domain_filter.map(|d| d.trim().to_ascii_lowercase()).filter(|d| !d.is_empty());
    cookies
        .iter()
        .filter(|c| {
            if let Some(ref f) = df {
                c["domain"].as_str().unwrap_or("").to_ascii_lowercase().contains(f)
            } else {
                true
            }
        })
        .take(100)
        .map(|c| {
            json!({
                "name": c["name"].as_str().unwrap_or(""),
                "domain": c["domain"].as_str().unwrap_or(""),
                "path": c["path"].as_str().unwrap_or("/"),
                "expires": c["expires"],
                "secure": c["secure"].as_bool().unwrap_or(false),
                "httpOnly": c["httpOnly"].as_bool().unwrap_or(false),
                "sameSite": c["sameSite"].as_str().unwrap_or(""),
            })
        })
        .collect()
}

/// Decides whether an offline-CDP error should transparently auto-launch the
/// dedicated automation browser (`127.0.0.1:9223`) once, guarded by cooldown
/// (`AF-19`) so a broken Chrome binary never infinite-loops.
pub struct CdpAutoLaunchGuard {
    last_attempt_ms: Option<u64>,
    cooldown_ms: u64,
}

impl CdpAutoLaunchGuard {
    pub const fn new(cooldown_ms: u64) -> Self {
        Self {
            last_attempt_ms: None,
            cooldown_ms,
        }
    }

    pub fn should_auto_launch(
        &mut self,
        action: &str,
        err: &str,
        auto_launch_enabled: bool,
        now_ms: u64,
    ) -> bool {
        if !auto_launch_enabled {
            return false;
        }
        if !matches!(
            action,
            "open" | "navigate" | "tabs" | "smart_read" | "read" | "form_inspect"
        ) {
            return false;
        }
        let low = err.to_ascii_lowercase();
        let is_offline = low.contains("dedicated browser is offline")
            || low.contains("offline on 127.0.0.1:9223");
        if !is_offline {
            return false;
        }
        if let Some(prev) = self.last_attempt_ms {
            if now_ms.saturating_sub(prev) < self.cooldown_ms {
                return false;
            }
        }
        self.last_attempt_ms = Some(now_ms);
        true
    }
}

fn global_auto_launch_guard() -> &'static std::sync::Mutex<CdpAutoLaunchGuard> {
    static GUARD: std::sync::OnceLock<std::sync::Mutex<CdpAutoLaunchGuard>> =
        std::sync::OnceLock::new();
    GUARD.get_or_init(|| std::sync::Mutex::new(CdpAutoLaunchGuard::new(15_000)))
}

/// Masks volatile clock strings (`14:21:05`, `2:05`) and relative timestamps
/// (`12s ago`, `3 mins ago`, `2 hours ago`) strictly for diff-equality keys so
/// live clocks/badges do not cause false DOM diff churn, while preserving real
/// prices (`$12.50`), quantities, and `Page 2 of 3` counters (`AF-19`).
pub fn normalize_volatile_time_key(line: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let words: Vec<&str> = line.split_whitespace().collect();
    let mut i = 0usize;
    while i < words.len() {
        let w = words[i];
        let trimmed = w.trim_matches(|c: char| matches!(c, ',' | '.' | '(' | ')' | '[' | ']'));
        let segs: Vec<&str> = trimmed.split(':').collect();
        let is_colon_time = (2..=3).contains(&segs.len())
            && trimmed.len() >= 4
            && trimmed.len() <= 8
            && !segs[0].is_empty()
            && segs[0].len() <= 2
            && segs[0].bytes().all(|b| b.is_ascii_digit())
            && segs[1..]
                .iter()
                .all(|seg| seg.len() == 2 && seg.bytes().all(|b| b.is_ascii_digit()));
        if is_colon_time {
            tokens.push("<TIME>".into());
            i += 1;
            continue;
        }
        let next_ago = words
            .get(i + 1)
            .is_some_and(|n| n.trim_matches('.').eq_ignore_ascii_case("ago"));
        let next2_ago = words
            .get(i + 2)
            .is_some_and(|n| n.trim_matches('.').eq_ignore_ascii_case("ago"));
        if next_ago
            && trimmed.len() >= 2
            && trimmed[..trimmed.len() - 1]
                .bytes()
                .all(|b| b.is_ascii_digit())
            && matches!(trimmed.as_bytes()[trimmed.len() - 1], b's' | b'm' | b'h')
        {
            tokens.push("<REL_TIME>".into());
            i += 2;
            continue;
        }
        if next2_ago
            && !trimmed.is_empty()
            && trimmed.bytes().all(|b| b.is_ascii_digit())
            && words.get(i + 1).is_some_and(|u| {
                matches!(
                    u.to_ascii_lowercase().as_str(),
                    "sec"
                        | "secs"
                        | "second"
                        | "seconds"
                        | "min"
                        | "mins"
                        | "minute"
                        | "minutes"
                        | "hr"
                        | "hrs"
                        | "hour"
                        | "hours"
                )
            })
        {
            tokens.push("<REL_TIME>".into());
            i += 3;
            continue;
        }
        tokens.push(w.to_owned());
        i += 1;
    }
    tokens.join(" ")
}

#[derive(Default)]
pub struct PerTabDomCache {
    tabs: std::collections::HashMap<String, (std::collections::HashSet<String>, Vec<(String, String)>)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DomDeltaResult {
    pub output: String,
    pub saved_pct: usize,
    pub changed_lines: usize,
    pub is_delta: bool,
}

impl PerTabDomCache {
    pub fn diff_and_update(&mut self, tab_key: &str, curr_page: &str) -> DomDeltaResult {
        let curr_pairs: Vec<(String, String)> = curr_page
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|l| (normalize_volatile_time_key(l), l.to_owned()))
            .collect();
        let curr_keys: std::collections::HashSet<String> =
            curr_pairs.iter().map(|(k, _)| k.clone()).collect();

        let result = if let Some((prev_keys, prev_pairs)) = self.tabs.get(tab_key) {
            let mut added = Vec::new();
            let mut removed = Vec::new();
            for (k, raw) in &curr_pairs {
                if !prev_keys.contains(k) {
                    added.push(format!("+ {raw}"));
                }
            }
            for (k, raw) in prev_pairs {
                if !curr_keys.contains(k) {
                    removed.push(format!("- {raw}"));
                }
            }
            let changed_lines = added.len() + removed.len();
            let out = if changed_lines == 0 {
                "(no visible DOM text changes)".into()
            } else {
                let mut lines = Vec::new();
                lines.extend(added.into_iter().take(40));
                lines.extend(removed.into_iter().take(20));
                lines.join("\n")
            };
            let full = curr_page.len().max(1);
            let saved_pct = if out.len() >= full {
                0
            } else {
                ((full - out.len()) * 100) / full
            };
            DomDeltaResult {
                output: out,
                saved_pct,
                changed_lines,
                is_delta: true,
            }
        } else {
            DomDeltaResult {
                output: curr_page.to_owned(),
                saved_pct: 0,
                changed_lines: curr_pairs.len(),
                is_delta: false,
            }
        };

        if self.tabs.len() >= 32 && !self.tabs.contains_key(tab_key) {
            if let Some(first) = self.tabs.keys().next().cloned() {
                self.tabs.remove(&first);
            }
        }
        self.tabs
            .insert(tab_key.to_owned(), (curr_keys, curr_pairs));
        result
    }
}

fn global_tab_dom_cache() -> &'static std::sync::Mutex<PerTabDomCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<PerTabDomCache>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(PerTabDomCache::default()))
}

/// Computes a clock-masked semantic line-level delta between previous and current
/// page text snapshots (`AF-19`). Returns `(diff_summary, reduction_pct)`.
pub fn compute_dom_diff(prev: &str, curr: &str) -> (String, usize) {
    let prev_pairs: Vec<(String, &str)> = prev
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| (normalize_volatile_time_key(l), l))
        .collect();
    let prev_keys: std::collections::HashSet<&str> =
        prev_pairs.iter().map(|(k, _)| k.as_str()).collect();
    let curr_pairs: Vec<(String, &str)> = curr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| (normalize_volatile_time_key(l), l))
        .collect();
    let curr_keys: std::collections::HashSet<&str> =
        curr_pairs.iter().map(|(k, _)| k.as_str()).collect();
    let mut added = Vec::new();
    let mut removed = Vec::new();
    for (k, raw) in &curr_pairs {
        if !prev_keys.contains(k.as_str()) {
            added.push(format!("+ {raw}"));
        }
    }
    for (k, raw) in &prev_pairs {
        if !curr_keys.contains(k.as_str()) {
            removed.push(format!("- {raw}"));
        }
    }
    let mut out = String::new();
    if added.is_empty() && removed.is_empty() {
        out.push_str("(no visible DOM text changes)");
    } else {
        for line in added.iter().take(40) {
            out.push_str(line);
            out.push('\n');
        }
        for line in removed.iter().take(20) {
            out.push_str(line);
            out.push('\n');
        }
    }
    let full_len = curr.len().max(1);
    let diff_len = out.len();
    let saved = if diff_len >= full_len { 0 } else { ((full_len - diff_len) * 100) / full_len };
    (out.trim_end().to_string(), saved)
}

fn agent_tabs_lock() -> std::sync::MutexGuard<'static, Vec<String>> {
    AGENT_OPENED_TABS.get_or_init(|| std::sync::Mutex::new(Vec::new())).lock().unwrap()
}

fn track_agent_tab(id: &str) {
    if id.is_empty() { return; }
    let mut list = agent_tabs_lock();
    if !list.iter().any(|x| x == id) {
        list.push(id.to_string());
        if list.len() > 64 {
            let drain = list.len() - 64;
            list.drain(0..drain);
        }
    }
}

pub fn agent_opened_tabs_count() -> usize {
    agent_tabs_lock().len()
}

fn close_agent_tabs_on_port(port: u16) -> Result<String, String> {
    invalidate_discovery_cache();
    let ids: Vec<String> = agent_tabs_lock().clone();
    if ids.is_empty() {
        return Ok("[close_agent_tabs] No agent-opened tabs to close (your personal tabs are untouched).".into());
    }
    for id in &ids {
        crate::cdp_pool::evict_target(id);
    }
    let mut closed_ids: Vec<String> = Vec::new();
    if let Some(bws) = find_devtools_browser_ws(port) {
        if let Ok(mut bsess) = WsCdp::connect(&bws, 4000) {
            let reqs: Vec<(&str, Value)> = ids
                .iter()
                .map(|id| ("Target.closeTarget", json!({"targetId": id})))
                .collect();
            if bsess.call_pipeline(&reqs).is_ok() {
                closed_ids.extend(ids.iter().cloned());
            } else {
                for id in &ids {
                    if bsess.call("Target.closeTarget", json!({"targetId": id})).is_ok() {
                        closed_ids.push(id.clone());
                    }
                }
            }
            bsess.close();
        }
    } else {
        for id in &ids {
            if http_req(port, "GET", &format!("/json/close/{id}"), 3000).is_some() {
                closed_ids.push(id.clone());
            }
        }
    }
    if !closed_ids.is_empty() {
        let mut list = agent_tabs_lock();
        list.retain(|x| !closed_ids.contains(x));
    }
    Ok(format!(
        "[close_agent_tabs] Closed {}/{} agent-opened tab(s) (personal tabs untouched).",
        closed_ids.len(),
        ids.len()
    ))
}

pub fn close_agent_tabs_blocking() -> Result<String, String> {
    let (port, _) = discover_port_and_tabs(None)?;
    close_agent_tabs_on_port(port)
}

fn check_tab_privacy(url: &str, title: &str, action: &str) -> Result<(), String> {
    if let Some(matched) = crate::privacy::global().check_url_or_title_sensitive(url, title) {
        return Err(crate::privacy::PrivacyGuard::redact_message(
            &matched,
            &format!("Browser({action})"),
        ));
    }
    Ok(())
}

/// Optional `AF-32` tab-id and strict origin verification prior to mutating CDP actions.
/// Enforces exact `(expected_tab_id, strict OriginKey)` when supplied while preserving
/// backwards compatibility for existing callers that omit expected identity hints.
fn verify_optional_tab_guard(a: &Value, tab: &TabInfo) -> Result<(), String> {
    let exp_tab = a
        .get("expected_tab_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let exp_url = a
        .get("expected_url")
        .or_else(|| a.get("expected_origin"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if exp_tab.is_none() && exp_url.is_none() {
        return Ok(());
    }
    let want_tab = exp_tab.unwrap_or(&tab.id);
    let want_url = exp_url.unwrap_or(&tab.url);
    match crate::pilot::browser_guard::verify_tab_identity(want_tab, want_url, &tab.id, &tab.url) {
        crate::pilot::browser_guard::TabIdentityVerdict::Verified => Ok(()),
        crate::pilot::browser_guard::TabIdentityVerdict::Blocked { reason } => Err(format!(
            "[AF-32 TAB GUARD BLOCKED] {reason} (live_tab={}, live_url={})",
            tab.id, tab.url
        )),
    }
}

fn value_to_form_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Post-fill readback verification and sensitive-field masking (`AF-32`).
fn format_and_verify_form_fill_result(
    fields_obj: &serde_json::Map<String, Value>,
    d: &Value,
    skip_missing: bool,
) -> Result<String, String> {
    let ok_c = d["okCount"].as_u64().unwrap_or(0);
    let fail_c = d["failCount"].as_u64().unwrap_or(0);
    let missing_req: Vec<&str> = d["missingRequired"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
        .unwrap_or_default();
    let mut out = vec![format!(
        "Form Fill complete: {ok_c} filled & verified, {fail_c} failed [background via CDP Runtime.evaluate]"
    )];
    let mut checks: Vec<crate::pilot::browser_guard::FormFieldCheck> = Vec::new();
    if let Some(arr) = d["report"].as_array() {
        for r in arr {
            let k = r["key"].as_str().unwrap_or("");
            let ftype = r["type"].as_str().unwrap_or("");
            let is_password = ftype.eq_ignore_ascii_case("password")
                || crate::pilot::browser_guard::is_sensitive_field_name(k);
            let is_required = r["required"].as_bool().unwrap_or(false);
            let kind = r["kind"].as_str().unwrap_or("text");
            if r["ok"].as_bool().unwrap_or(false) {
                let rb_display = if is_password {
                    "<masked>"
                } else {
                    r["readback"].as_str().unwrap_or("")
                };
                out.push(format!("  OK   {k} -> readback={rb_display:?}"));
            } else {
                out.push(format!(
                    "  FAIL {k}: {}",
                    r["reason"].as_str().unwrap_or("error")
                ));
            }
            if kind == "text" {
                if let (Some(exp_val), Some(obs_val)) = (fields_obj.get(k), r["readback"].as_str()) {
                    checks.push(crate::pilot::browser_guard::FormFieldCheck {
                        field_name: k.to_owned(),
                        expected_value: value_to_form_string(exp_val),
                        observed_value: obs_val.to_owned(),
                        is_required,
                        is_password,
                    });
                }
            }
        }
    }
    if skip_missing {
        for miss in &missing_req {
            checks.push(crate::pilot::browser_guard::FormFieldCheck {
                field_name: (*miss).to_owned(),
                expected_value: String::new(),
                observed_value: String::new(),
                is_required: true,
                is_password: crate::pilot::browser_guard::is_sensitive_field_name(miss),
            });
        }
    }
    if !missing_req.is_empty() {
        out.push(format!(
            "  MISSING_REQUIRED ({}): {}",
            missing_req.len(),
            missing_req.join(", ")
        ));
    }
    let integrity_failed = match crate::pilot::browser_guard::verify_form_fill_integrity(&checks) {
        crate::pilot::browser_guard::FormIntegrityVerdict::Verified { .. } => false,
        crate::pilot::browser_guard::FormIntegrityVerdict::Failed { defects } => {
            for def in &defects {
                out.push(format!(
                    "  [AF-32 FORM_INTEGRITY] {}: {} ({})",
                    def.field_name, def.kind, def.detail
                ));
            }
            true
        }
    };
    if fail_c > 0 || integrity_failed || (skip_missing && !missing_req.is_empty()) {
        Err(out.join("\n"))
    } else {
        Ok(out.join("\n"))
    }
}

/// Classifies resolved DOM pre-flight metadata (`innerText`, `ariaLabel`, `value`, `type`, `formAction`)
/// for opaque selectors like `#btn-42` or `[7]` (`[W15-02]`).
pub(crate) fn classify_dom_preflight_meta(
    action: &str,
    selector: &str,
    inner_text: &str,
    aria_label: &str,
    value: &str,
    input_type: &str,
    form_action: &str,
) -> Option<(&'static str, String)> {
    classify_dom_preflight_meta_with_host(
        action,
        selector,
        inner_text,
        aria_label,
        value,
        input_type,
        form_action,
        "",
    )
}

pub(crate) fn classify_dom_preflight_meta_with_host(
    action: &str,
    selector: &str,
    inner_text: &str,
    aria_label: &str,
    value: &str,
    input_type: &str,
    form_action: &str,
    host: &str,
) -> Option<(&'static str, String)> {
    let host_trim = host.trim();
    for candidate in [inner_text, aria_label, value, selector, form_action] {
        let c = candidate.trim();
        if c.is_empty() {
            continue;
        }
        if let Some(reason) = crate::safety_gate::classify_browser_action(action, c, None) {
            return Some((reason, c.chars().take(56).collect()));
        }
        if !host_trim.is_empty() {
            let combined = format!("{host_trim} {c}");
            if let Some(reason) = crate::safety_gate::classify_browser_action(action, &combined, None) {
                return Some((reason, c.chars().take(56).collect()));
            }
        }
    }
    if input_type.trim().eq_ignore_ascii_case("submit") {
        let lbl = if !inner_text.trim().is_empty() {
            inner_text.trim()
        } else if !value.trim().is_empty() {
            value.trim()
        } else {
            selector.trim()
        };
        if !host_trim.is_empty() {
            let combined = format!("{host_trim} submit {lbl}");
            if let Some(reason) = crate::safety_gate::classify_browser_action(action, &combined, None) {
                if crate::safety_gate::is_outbound_comms_reason(reason) {
                    return Some((reason, lbl.chars().take(56).collect()));
                }
            }
        }
        return Some(("browser:submit", lbl.chars().take(56).collect()));
    }
    None
}

const CDP_PREFLIGHT_POOL_CAP: usize = 4;
const CDP_PREFLIGHT_IDLE_TTL: Duration = Duration::from_secs(30);

struct CdpPreflightEntry {
    key: (u16, String),
    sess: WsCdp,
    last_used: Instant,
}

/// Bounded LRU pool (cap 4, 30s idle TTL) of warm `WsCdp` sessions for 1-3ms DOM pre-flight (`[W17-01]`).
struct CdpPreflightPool {
    entries: Vec<CdpPreflightEntry>,
    last_tab: Option<(Option<u16>, Option<String>, u16, String, Instant)>,
}

impl CdpPreflightPool {
    fn new() -> Self {
        Self {
            entries: Vec::with_capacity(CDP_PREFLIGHT_POOL_CAP),
            last_tab: None,
        }
    }

    fn prune_expired(&mut self, now: Instant) {
        let old = std::mem::take(&mut self.entries);
        for e in old {
            if now.duration_since(e.last_used) < CDP_PREFLIGHT_IDLE_TTL {
                self.entries.push(e);
            } else {
                e.sess.close();
            }
        }
    }

    fn take(&mut self, key: &(u16, String)) -> Option<WsCdp> {
        let now = Instant::now();
        self.prune_expired(now);
        if let Some(pos) = self.entries.iter().position(|e| &e.key == key) {
            Some(self.entries.remove(pos).sess)
        } else {
            None
        }
    }

    fn put(&mut self, key: (u16, String), sess: WsCdp) {
        let now = Instant::now();
        self.prune_expired(now);
        let old = std::mem::take(&mut self.entries);
        for e in old {
            if e.key == key {
                e.sess.close();
            } else {
                self.entries.push(e);
            }
        }
        while self.entries.len() >= CDP_PREFLIGHT_POOL_CAP {
            let oldest = self.entries.remove(0);
            oldest.sess.close();
        }
        self.entries.push(CdpPreflightEntry {
            key,
            sess,
            last_used: now,
        });
    }

    fn cached_target(&self, explicit_port: Option<u16>, tab_spec: &Option<String>) -> Option<(u16, String)> {
        if let Some((ep, ts, port, ws, at)) = &self.last_tab {
            if *ep == explicit_port && *ts == *tab_spec && at.elapsed() < Duration::from_secs(5) {
                return Some((*port, ws.clone()));
            }
        }
        None
    }

    fn remember_target(&mut self, explicit_port: Option<u16>, tab_spec: Option<String>, port: u16, ws: String) {
        self.last_tab = Some((explicit_port, tab_spec, port, ws, Instant::now()));
    }

    fn clear_cached_target(&mut self) {
        self.last_tab = None;
    }
}

fn cdp_preflight_pool() -> &'static std::sync::Mutex<CdpPreflightPool> {
    static POOL: OnceLock<std::sync::Mutex<CdpPreflightPool>> = OnceLock::new();
    POOL.get_or_init(|| std::sync::Mutex::new(CdpPreflightPool::new()))
}

/// `[W19-01]` Flushes `CdpPreflightPool::last_tab` on tab switches/closes/navigations so
/// preflight checks never inspect a stale tab.
pub(crate) fn invalidate_cdp_preflight_target() {
    if let Ok(mut g) = cdp_preflight_pool().lock() {
        g.clear_cached_target();
    }
}

type PreflightMeta = (String, String, String, String, String, String);

fn parse_preflight_meta_json(raw: &Value) -> Option<PreflightMeta> {
    let s = raw.as_str()?;
    let v: Value = serde_json::from_str(s).ok()?;
    Some((
        v["innerText"].as_str().unwrap_or("").to_string(),
        v["ariaLabel"].as_str().unwrap_or("").to_string(),
        v["value"].as_str().unwrap_or("").to_string(),
        v["type"].as_str().unwrap_or("").to_string(),
        v["formAction"].as_str().unwrap_or("").to_string(),
        v["host"].as_str().unwrap_or("").to_string(),
    ))
}

fn eval_preflight_on_session(sess: &mut WsCdp, selector: &str) -> Result<Option<PreflightMeta>, String> {
    let sel_json = serde_json::to_string(selector).map_err(|e| e.to_string())?;
    // `[W21-01]` Walk document, same-origin iframes, and open shadow roots with bounded depth (<=8)
    // and bounded shadow-host count (<=400) — removing the old 600-total-DOM-node cap that caused
    // false-positive `browser:preflight_unverified` prompts on large SPAs.
    let js = format!(
        "(() => {{ const sel = {sel_json}; let hostsVisited = 0; let nodesVisited = 0; const MAX_DEPTH = 8; const MAX_HOSTS = 400; const MAX_NODES = 12000; const findDeep = (root, depth) => {{ if (!root || depth > MAX_DEPTH || nodesVisited >= MAX_NODES || !root.querySelector) return null; let hit = root.querySelector(sel); if (hit) return hit; const iframes = root.querySelectorAll ? root.querySelectorAll('iframe') : []; for (let i = 0; i < iframes.length && hostsVisited < MAX_HOSTS && nodesVisited < MAX_NODES; i++) {{ hostsVisited++; try {{ if (iframes[i].contentDocument) {{ hit = findDeep(iframes[i].contentDocument, depth + 1); if (hit) return hit; }} }} catch (_) {{}} }} const ownerDoc = root.ownerDocument || root; if (ownerDoc && typeof ownerDoc.createTreeWalker === 'function') {{ const walker = ownerDoc.createTreeWalker(root, NodeFilter.SHOW_ELEMENT); let n = walker.nextNode(); while (n && hostsVisited < MAX_HOSTS && nodesVisited < MAX_NODES) {{ nodesVisited++; if (n.shadowRoot) {{ hostsVisited++; hit = findDeep(n.shadowRoot, depth + 1); if (hit) return hit; }} n = walker.nextNode(); }} }} return null; }}; const el = findDeep(document, 0); if (!el) return null; return JSON.stringify({{ innerText: (el.innerText || el.textContent || '').trim().slice(0, 120), ariaLabel: (el.getAttribute('aria-label') || el.getAttribute('title') || '').trim().slice(0, 120), value: (el.value || '').toString().trim().slice(0, 80), type: (el.getAttribute('type') || '').trim(), formAction: (el.form && el.form.action ? el.form.action : '').toString().slice(0, 120), host: ((el.ownerDocument && el.ownerDocument.defaultView && el.ownerDocument.defaultView.location && el.ownerDocument.defaultView.location.hostname) ? el.ownerDocument.defaultView.location.hostname : (window.location && window.location.hostname ? window.location.hostname : '')).toLowerCase().slice(0, 120) }}); }})()"
    );
    let raw = sess.eval_value(&js, false)?;
    if raw.is_null() {
        return Ok(None);
    }
    Ok(parse_preflight_meta_json(&raw))
}

fn eval_node_preflight_on_session(sess: &mut WsCdp, backend_node_id: i64) -> Result<Option<PreflightMeta>, String> {
    let resolved = sess.call("DOM.resolveNode", json!({ "backendNodeId": backend_node_id }))?;
    let obj_id = match resolved.pointer("/object/objectId").and_then(|v| v.as_str()) {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => return Ok(None),
    };
    let res = sess.call(
        "Runtime.callFunctionOn",
        json!({
            "objectId": obj_id,
            "returnByValue": true,
            "functionDeclaration": "function() { const el = this; if (!el) return null; return JSON.stringify({ innerText: (el.innerText || el.textContent || '').trim().slice(0, 120), ariaLabel: (el.getAttribute && (el.getAttribute('aria-label') || el.getAttribute('title')) || '').trim().slice(0, 120), value: (el.value || '').toString().trim().slice(0, 80), type: (el.getAttribute && el.getAttribute('type') || '').trim(), formAction: (el.form && el.form.action ? el.form.action : '').toString().slice(0, 120), host: ((el.ownerDocument && el.ownerDocument.defaultView && el.ownerDocument.defaultView.location && el.ownerDocument.defaultView.location.hostname) ? el.ownerDocument.defaultView.location.hostname : (window.location && window.location.hostname ? window.location.hostname : '')).toLowerCase().slice(0, 120) }); }"
        }),
    )?;
    let raw = res.pointer("/result/value").cloned().unwrap_or(Value::Null);
    if raw.is_null() {
        return Ok(None);
    }
    Ok(parse_preflight_meta_json(&raw))
}

fn run_pooled_cdp_preflight<F>(
    explicit_port: Option<u16>,
    tab_spec: Option<String>,
    op: F,
) -> Result<Option<PreflightMeta>, String>
where
    F: Fn(&mut WsCdp) -> Result<Option<PreflightMeta>, String>,
{
    // 1. Fast warm path (1-3ms): reuse cached (port, ws_url) + pooled WsCdp session
    let cached_key = cdp_preflight_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cached_target(explicit_port, &tab_spec);
    if let Some(key) = cached_key {
        let warm = cdp_preflight_pool()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take(&key);
        if let Some(mut sess) = warm {
            if let Ok(meta) = op(&mut sess) {
                cdp_preflight_pool()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .put(key, sess);
                return Ok(meta);
            }
            sess.close();
        }
    }

    // 2. Cold reconnect path (bounded timeout)
    let (port, tabs) = discover_port_and_tabs(explicit_port)?;
    let tab = pick_tab(&tabs, tab_spec.as_deref())?;
    let key = (port, tab.ws.clone());
    let mut sess = match cdp_preflight_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take(&key)
    {
        Some(s) => s,
        None => WsCdp::connect(&tab.ws, 40)?,
    };
    match op(&mut sess) {
        Ok(meta) => {
            let mut pool = cdp_preflight_pool().lock().unwrap_or_else(|e| e.into_inner());
            pool.remember_target(explicit_port, tab_spec, port, tab.ws.clone());
            pool.put(key, sess);
            Ok(meta)
        }
        Err(e) => {
            sess.close();
            Err(e)
        }
    }
}

async fn resolve_dom_preflight_label_pooled(
    selector: &str,
    explicit_port: Option<u16>,
    tab_spec: Option<String>,
) -> Result<Option<PreflightMeta>, String> {
    let sel_owned = selector.to_string();
    let is_warm = cdp_preflight_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cached_target(explicit_port, &tab_spec)
        .is_some();
    let budget_ms = if is_warm { 25 } else { 40 };
    let fut = tokio::task::spawn_blocking(move || {
        run_pooled_cdp_preflight(explicit_port, tab_spec, |sess| {
            eval_preflight_on_session(sess, &sel_owned)
        })
    });
    match tokio::time::timeout(std::time::Duration::from_millis(budget_ms), fut).await {
        Ok(Ok(res)) => res,
        Ok(Err(e)) => Err(format!("preflight join error: {e}")),
        Err(_) => Err(format!("preflight timed out after {budget_ms}ms")),
    }
}

async fn resolve_node_preflight_label_pooled(
    backend_node_id: i64,
    explicit_port: Option<u16>,
    tab_spec: Option<String>,
) -> Result<Option<PreflightMeta>, String> {
    let is_warm = cdp_preflight_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cached_target(explicit_port, &tab_spec)
        .is_some();
    let budget_ms = if is_warm { 25 } else { 40 };
    let fut = tokio::task::spawn_blocking(move || {
        run_pooled_cdp_preflight(explicit_port, tab_spec, |sess| {
            eval_node_preflight_on_session(sess, backend_node_id)
        })
    });
    match tokio::time::timeout(std::time::Duration::from_millis(budget_ms), fut).await {
        Ok(Ok(res)) => res,
        Ok(Err(e)) => Err(format!("node preflight join error: {e}")),
        Err(_) => Err(format!("node preflight timed out after {budget_ms}ms")),
    }
}

/// Fail-closed evaluator for pooled DOM pre-flight results (`[W17-01]`):
/// timeouts or CDP errors on opaque selectors trigger `browser:preflight_unverified` instead of failing open.
fn evaluate_preflight_outcome(
    action: &str,
    target_desc: &str,
    res: Result<Option<PreflightMeta>, String>,
) -> Option<(&'static str, String)> {
    match res {
        Ok(Some((inner_text, aria_label, value, input_type, form_action, host))) => {
            classify_dom_preflight_meta_with_host(
                action,
                target_desc,
                &inner_text,
                &aria_label,
                &value,
                &input_type,
                &form_action,
                &host,
            )
        }
        // `[W19-01]` Fail closed when DOM preflight returns null (e.g. closed shadow DOM / cross-origin iframe).
        Ok(None) | Err(_) => Some((
            "browser:preflight_unverified",
            target_desc.trim().chars().take(56).collect(),
        )),
    }
}

/// CDP-native browser navigation rewind for `ActionJournal` (`[W17-02]`): uses
/// `Page.getNavigationHistory` + `Page.navigateToHistoryEntry` (falling back to `history.back()`).
pub(crate) fn rewind_browser_nav_cdp(
    prev_url: &str,
    port: Option<u16>,
    tab_id: Option<&str>,
) -> Result<String, String> {
    let (_, tabs) = discover_port_and_tabs(port)?;
    let tab = pick_tab(&tabs, tab_id)?;
    let mut sess = WsCdp::connect(&tab.ws, 2000)?;
    if let Ok(hist) = sess.call("Page.getNavigationHistory", json!({})) {
        let cur_idx = hist.get("currentIndex").and_then(|v| v.as_i64()).unwrap_or(0);
        if let Some(entries) = hist.get("entries").and_then(|v| v.as_array()) {
            let mut target_id: Option<i64> = None;
            if !prev_url.is_empty() {
                for (i, e) in entries.iter().enumerate().rev() {
                    if (i as i64) < cur_idx && e.get("url").and_then(|v| v.as_str()) == Some(prev_url) {
                        target_id = e.get("id").and_then(|v| v.as_i64());
                        break;
                    }
                }
            }
            if target_id.is_none() && cur_idx > 0 {
                target_id = entries
                    .get((cur_idx - 1) as usize)
                    .and_then(|e| e.get("id"))
                    .and_then(|v| v.as_i64());
            }
            if let Some(entry_id) = target_id {
                let r = sess.call("Page.navigateToHistoryEntry", json!({ "entryId": entry_id }));
                sess.close();
                r?;
                return Ok(format!("CDP Page.navigateToHistoryEntry(id={entry_id}) toward '{prev_url}'"));
            }
        }
    }
    let r = sess.eval_value("window.history.back(); true", false);
    sess.close();
    r?;
    Ok(format!("CDP history.back() toward '{prev_url}'"))
}

async fn gate_browser_step(
    st: &Arc<AppState>,
    action: &str,
    a: &Value,
) -> Result<(), String> {
    let ov = &st.overlay;
    match action {
        "click" => {
            let sel = a.get("selector").and_then(|v| v.as_str()).unwrap_or("");
            let txt = a.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let target = if !txt.trim().is_empty() { txt } else { sel };
            if let Some(reason) = crate::safety_gate::classify_browser_action("click", target, None) {
                let preview: String = target.chars().take(56).collect();
                crate::safety_gate::global_gate()
                    .check_async("Browser.click", &preview, reason, crate::interrupt::global(), |info| {
                        ov.notify_safety_gate(info);
                    })
                    .await?;
            } else if crate::safety_gate::global_gate().is_enabled() && !sel.trim().is_empty() {
                // Wave 17 [W17-01]: Warm-pooled 1-3ms DOM pre-flight with fail-closed guard.
                let explicit_port = a.get("port").and_then(|v| v.as_u64()).map(|p| p as u16);
                let tab_spec = a.get("tab").and_then(|v| v.as_str()).map(|s| s.to_string());
                let pre = resolve_dom_preflight_label_pooled(sel, explicit_port, tab_spec).await;
                if let Some((reason, preview)) = evaluate_preflight_outcome("click", sel, pre) {
                    crate::safety_gate::global_gate()
                        .check_async("Browser.click", &preview, reason, crate::interrupt::global(), |info| {
                            ov.notify_safety_gate(info);
                        })
                        .await?;
                }
            }
        }
        "click_node" => {
            let label = a
                .get("label")
                .or_else(|| a.get("text"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if let Some(reason) = crate::safety_gate::classify_browser_action("click_node", label, None) {
                let preview: String = label.chars().take(56).collect();
                crate::safety_gate::global_gate()
                    .check_async("Browser.click_node", &preview, reason, crate::interrupt::global(), |info| {
                        ov.notify_safety_gate(info);
                    })
                    .await?;
            } else if crate::safety_gate::global_gate().is_enabled() {
                // `[W19-01]` Always run CDP node preflight when SafetyGate is enabled, even if caller
                // supplied a benign `label` hint, so spoofed labels cannot bypass DOM inspection.
                if let Some(bid) = a.get("backend_node_id").and_then(|v| v.as_i64()) {
                    let explicit_port = a.get("port").and_then(|v| v.as_u64()).map(|p| p as u16);
                    let tab_spec = a.get("tab").and_then(|v| v.as_str()).map(|s| s.to_string());
                    let desc = format!("backend_node_id={bid}");
                    let pre = resolve_node_preflight_label_pooled(bid, explicit_port, tab_spec).await;
                    if let Some((reason, preview)) = evaluate_preflight_outcome("click_node", &desc, pre) {
                        crate::safety_gate::global_gate()
                            .check_async("Browser.click_node", &preview, reason, crate::interrupt::global(), |info| {
                                ov.notify_safety_gate(info);
                            })
                            .await?;
                    }
                } else {
                    // `[W21-01]` Fail closed when `backend_node_id` is missing/invalid under SafetyGate.
                    let preview: String = if label.is_empty() {
                        "missing backend_node_id".into()
                    } else {
                        label.chars().take(56).collect()
                    };
                    crate::safety_gate::global_gate()
                        .check_async(
                            "Browser.click_node",
                            &preview,
                            "browser:preflight_unverified",
                            crate::interrupt::global(),
                            |info| {
                                ov.notify_safety_gate(info);
                            },
                        )
                        .await?;
                }
            }
        }
        "form_fill" => {
            let submit = a.get("submit").and_then(|v| v.as_bool()).unwrap_or(false)
                || a.get("submit_selector").and_then(|v| v.as_str()).map(|s| !s.trim().is_empty()).unwrap_or(false);
            if submit {
                let target = a.get("submit_selector").and_then(|v| v.as_str()).unwrap_or("submit");
                if let Some(reason) = crate::safety_gate::classify_browser_action("form_fill", target, None) {
                    let preview: String = target.chars().take(56).collect();
                    crate::safety_gate::global_gate()
                        .check_async("Browser.form_fill", &preview, reason, crate::interrupt::global(), |info| {
                            ov.notify_safety_gate(info);
                        })
                        .await?;
                } else if crate::safety_gate::global_gate().is_enabled() && !target.trim().is_empty() {
                    let explicit_port = a.get("port").and_then(|v| v.as_u64()).map(|p| p as u16);
                    let tab_spec = a.get("tab").and_then(|v| v.as_str()).map(|s| s.to_string());
                    let pre = resolve_dom_preflight_label_pooled(target, explicit_port, tab_spec).await;
                    if let Some((reason, preview)) = evaluate_preflight_outcome("form_fill", target, pre) {
                        crate::safety_gate::global_gate()
                            .check_async("Browser.form_fill", &preview, reason, crate::interrupt::global(), |info| {
                                ov.notify_safety_gate(info);
                            })
                            .await?;
                    }
                }
            }
        }
        "eval" => {
            let js = a.get("js").or_else(|| a.get("expression")).and_then(|v| v.as_str()).unwrap_or("");
            if let Some(reason) = crate::safety_gate::classify_browser_action("eval", "", Some(js)) {
                let preview: String = js.trim().chars().take(56).collect();
                crate::safety_gate::global_gate()
                    .check_async("Browser.eval", &preview, reason, crate::interrupt::global(), |info| {
                        ov.notify_safety_gate(info);
                    })
                    .await?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub async fn run(st: &Arc<AppState>, a: &Value) -> Result<String, String> {
    let action = a["action"]
        .as_str()
        .ok_or("Browser requires 'action' (tabs|open|navigate|close|read|click|fill|select|check|upload|wait_for|eval|screenshot)")?
        .to_lowercase();
    let explicit_port = a.get("port").and_then(|v| v.as_u64()).map(|p| p as u16);
    let tab_spec = a.get("tab").and_then(|v| v.as_str()).map(|s| s.to_string());
    // A measurement switch for the harness: its runs must not reach into the
    // automation browser that other work is using.
    if std::env::var("PILOT_BROWSER").as_deref() == Ok("0") {
        return Err("The Browser tool is off in this run. Use the view and Click on the window.".into());
    }

    // Wave 13 [W13-02]: Universal SafetyGate across Browser click, click_node, form_fill, eval, and burst.
    if action == "burst" {
        if let Some(steps) = a.get("steps").and_then(|v| v.as_array()) {
            for step in steps {
                if let Some(sub_act) = step.get("action").and_then(|v| v.as_str()) {
                    gate_browser_step(st, &sub_act.to_ascii_lowercase(), step).await?;
                }
            }
        }
    } else {
        gate_browser_step(st, &action, a).await?;
    }

    if action == "proof_screenshot" {
        let force_proof = a.get("force_proof").and_then(|v| v.as_bool()).unwrap_or(false);
        let quality = a.get("quality").and_then(|v| v.as_u64()).unwrap_or(78).clamp(30, 95);
        let shot = tokio::task::spawn_blocking(move || -> Result<(Option<String>, Vec<u8>, String, String), String> {
            let (_, tabs) = discover_port_and_tabs(explicit_port)?;
            let tab = pick_tab(&tabs, tab_spec.as_deref())?;
            check_tab_privacy(&tab.url, &tab.title, "proof_screenshot")?;
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            // Auto-Privacy Guard: skip capture if visible password / payment card / 2FA code inputs exist
            if !force_proof {
                let priv_js = r#"(() => {
                    const vis = el => el && el.offsetParent !== null && getComputedStyle(el).visibility !== 'hidden';
                    const pw = Array.from(document.querySelectorAll('input[type="password"]')).some(vis);
                    const cc = Array.from(document.querySelectorAll('input[autocomplete*="cc-"], input[name*="card" i], input[name*="cvv" i], input[name*="cvc" i]')).some(vis);
                    const otp = Array.from(document.querySelectorAll('input[autocomplete="one-time-code"], input[name*="otp" i], input[name*="2fa" i]')).some(vis);
                    const reasons = [];
                    if (pw) reasons.push('password');
                    if (cc) reasons.push('payment');
                    if (otp) reasons.push('2fa');
                    return reasons.join(',');
                })()"#;
                if let Ok(Value::String(reasons)) = sess.eval_value(priv_js, false) {
                    if !reasons.is_empty() {
                        sess.close();
                        return Ok((Some(reasons), Vec::new(), tab.title.clone(), tab.url.clone()));
                    }
                }
            }
            let res = sess.call("Page.captureScreenshot", json!({"format": "jpeg", "quality": quality, "optimizeForSpeed": true}))?;
            sess.close();
            let b64 = res["data"].as_str().ok_or("CDP Page.captureScreenshot returned no data")?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| format!("base64 decode: {e}"))?;
            Ok((None, bytes, tab.title.clone(), tab.url.clone()))
        })
        .await
        .map_err(|e| format!("proof_screenshot failed: {e}"))??;

        let (sensitive, jpeg_bytes, title, url) = shot;
        if let Some(reasons) = sensitive {
            return Ok(format!(
                "[proof_screenshot skipped: sensitive field detected ({reasons}) on {title} ({url})]"
            ));
        }
        let kb = (jpeg_bytes.len() as f64) / 1024.0;
        let id = st.media.put("image/jpeg", jpeg_bytes, Duration::from_secs(600));
        let base = st
            .cfg
            .public_url
            .as_deref()
            .unwrap_or("http://127.0.0.1:8000")
            .trim_end_matches('/');
        let media_url = format!("{base}/media/{id}");
        return Ok(format!(
            "[proof_screenshot | {kb:.1} KB | expires 10m]\nTab: {title} ({url})\nURL: {media_url}"
        ));
    }

    if action == "screenshot" {
        let a_clone = a.clone();
        let png_and_meta = tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, String, String), String> {
            let (_, tabs) = discover_port_and_tabs(explicit_port)?;
            let tab = pick_tab(&tabs, tab_spec.as_deref())?;
            check_tab_privacy(&tab.url, &tab.title, "screenshot")?;
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            let res = sess.call("Page.captureScreenshot", json!({"format": "jpeg", "quality": 80, "optimizeForSpeed": true}))?;
            sess.close();
            let b64 = res["data"].as_str().ok_or("CDP Page.captureScreenshot returned no data")?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| format!("base64 decode: {e}"))?;
            Ok((bytes, tab.title.clone(), tab.url.clone()))
        })
        .await
        .map_err(|e| format!("browser task failed: {e}"))??;

        let (png_bytes, title, url) = png_and_meta;
        let question = a_clone
            .get("question")
            .and_then(|v| v.as_str())
            .unwrap_or("Describe the visible page layout, text, and controls")
            .to_string();
        #[cfg(windows)]
        {
            let analyzed = st
                .worker
                .run(move |ctx| -> Result<String, String> {
                    let frame = crate::look::decode_image_bytes(&png_bytes)?;
                    Ok(crate::look::analyze_frame_local(&frame, &mut ctx.ocr, &question))
                })
                .await
                .map_err(|e| e.to_string())?;
            return Ok(format!(
                "Tab: {title} ({url}) [background via CDP Page.captureScreenshot + on-device OCR/vision]\n{analyzed}"
            ));
        }
        #[cfg(not(windows))]
        {
            let _ = (&st, &question);
            let path = std::env::temp_dir().join(format!("browser-shot-{}.jpg", crate::util::rand_token(6)));
            std::fs::write(&path, &png_bytes).map_err(|e| format!("could not save screenshot: {e}"))?;
            return Ok(format!(
                "Tab: {title} ({url}) [CDP Page.captureScreenshot]\nSaved {} bytes to {}. On-device OCR/vision of screenshots is not available on macOS yet: use Browser read/form_inspect to get the page text and controls.",
                png_bytes.len(),
                path.display()
            ));
        }
    }

    let lock_key = format!("browser:{}:{}", explicit_port.unwrap_or(9223), tab_spec.as_deref().unwrap_or("default"));
    let _target_guard = crate::presence::lock_target(&lock_key).await;
    let a_owned = a.clone();
    let action_for_recall = action.clone();
    let out = tokio::task::spawn_blocking(move || {
        let mut res = run_blocking(&action, explicit_port, tab_spec.as_deref(), &a_owned);
        // Transparent Mid-Run Auto-Heal: cold-start offline CDP launch (`AF-19`)
        // or stale WebSocket / closed target / transient CDP drop.
        if let Err(ref e) = res {
            let auto_launch_enabled = a_owned
                .get("auto_launch")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let should_launch = global_auto_launch_guard()
                .lock()
                .map(|mut g| g.should_auto_launch(&action, e, auto_launch_enabled, now_ms))
                .unwrap_or(false);
            if should_launch {
                let target_port = explicit_port.unwrap_or(9223);
                if launch_signed_in_browser(target_port).is_ok() {
                    invalidate_discovery_cache();
                    if let Ok(healed_out) =
                        run_blocking(&action, explicit_port, tab_spec.as_deref(), &a_owned)
                    {
                        res = Ok(format!(
                            "{healed_out}\n[auto-healed: launched dedicated CDP browser on :{target_port}]"
                        ));
                    }
                }
            }
        }
        if let Err(ref e) = res {
            let el = e.to_ascii_lowercase();
            let recoverable = el.contains("websocket")
                || el.contains("connection reset")
                || el.contains("broken pipe")
                || el.contains("target closed")
                || el.contains("no such target")
                || el.contains("session closed");
            if recoverable && action != "launch_signed_in" {
                invalidate_discovery_cache();
                std::thread::sleep(std::time::Duration::from_millis(50));
                if let Ok(healed_out) = run_blocking(&action, explicit_port, tab_spec.as_deref(), &a_owned) {
                    res = Ok(format!("{healed_out}\n[auto-healed: re-attached fresh CDP session]"));
                }
            }
        }
        // Zero-Follow-Up Post-Action Delta (after_read: true) cuts 2 cloud LLM turns into 1
        let want_after = a_owned.get("after_read").and_then(|v| v.as_bool()).unwrap_or(false);
        if want_after {
            let mutating = matches!(
                action.as_str(),
                "open" | "navigate" | "click" | "fill" | "select" | "check" | "autofill_login" | "dismiss_blockers" | "form_fill"
            );
            if mutating {
                if let Ok(base_out) = res {
                    let settle_ms = a_owned.get("after_read_ms").and_then(|v| v.as_u64()).unwrap_or(180).clamp(0, 3000);
                    if settle_ms > 0 {
                        std::thread::sleep(std::time::Duration::from_millis(settle_ms));
                    }
                    let opened_id = if action == "open" {
                        base_out.split("id=").nth(1).and_then(|s| s.split(|c: char| c == ')' || c.is_whitespace() || c == ',').next()).filter(|s| !s.is_empty())
                    } else {
                        None
                    };
                    let delta_tab = if let Some(oid) = opened_id {
                        Some(oid)
                    } else if action == "open" {
                        a_owned.get("url").and_then(|v| v.as_str()).map(|u| {
                            u.trim_start_matches("https://").trim_start_matches("http://").split('/').next().unwrap_or("")
                        })
                    } else {
                        tab_spec.as_deref()
                    };
                    let delta_args = json!({"action": "smart_read", "compact": true});
                    let delta = run_blocking("smart_read", explicit_port, delta_tab, &delta_args)
                        .unwrap_or_else(|de| format!("[after_read unavailable: {de}]"));
                    return Ok(format!("{base_out}\n[after_read]\n{delta}"));
                }
            }
        }
        res
    })
    .await
    .map_err(|e| format!("browser task failed: {e}"))?;
    let mut out = out?;
    if matches!(action_for_recall.as_str(), "tabs" | "navigate" | "read" | "smart_read" | "form_inspect" | "open") {
        let header_url = out
            .lines()
            .take(2)
            .find_map(crate::agent::extract_first_url);
        let url_hint = a
            .get("url")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or(header_url);
        if let Some(recall) = crate::agent::maybe_inject_recall(&st.cfg.dir, None, url_hint.as_deref()) {
            out.push_str(&recall);
        }
    }
    Ok(out)
}

fn run_blocking(
    action: &str,
    explicit_port: Option<u16>,
    tab_spec: Option<&str>,
    a: &Value,
) -> Result<String, String> {
    if action == "launch_signed_in" || action == "enable_signed_in_cdp" {
        #[cfg(target_os = "macos")]
        let default_port = 9223;
        #[cfg(not(target_os = "macos"))]
        let default_port = 9223;
        let p = explicit_port.unwrap_or(default_port);
        return launch_signed_in_browser(p);
    }
    if action == "download_wait" {
        return run_download_wait(a);
    }
    if action == "tabs" {
        invalidate_discovery_cache();
    }
    let (port, tabs) = discover_port_and_tabs(explicit_port)?;

    match action {
        "tabs" => {
            let via = if tabs.first().map(|t| t.ws.contains("#target=")).unwrap_or(false) {
                "CDP WebSocket"
            } else {
                "CDP /json/list"
            };
            Ok(format!(
                "CDP port {port} ({} page tabs) [background via {via}]:\n{}",
                tabs.len(),
                format_tabs(&tabs)
            ))
        }

        "open" => {
            invalidate_discovery_cache();
            let target_url = a.get("url").and_then(|v| v.as_str()).unwrap_or("about:blank");
            // Chrome 136-158+ fast path: go straight to DevTools browser WS Target.createTarget (zero 404 penalty)
            if let Some(bws) = find_devtools_browser_ws(port) {
                if let Ok(mut bsess) = WsCdp::connect(&bws, 5000) {
                    let res = bsess.call("Target.createTarget", json!({"url": target_url, "background": true}));
                    bsess.close();
                    if let Ok(v) = res {
                        let id = v["targetId"].as_str().unwrap_or("");
                        if !id.is_empty() {
                            track_agent_tab(id);
                            let landed_url = await_opened_tab_ready(port, id, target_url);
                            return Ok(format!("Opened new tab id={id} url={landed_url} [background via CDP Target.createTarget]"));
                        }
                    }
                }
            }
            let safe_url = sanitize_cdp_new_url(target_url);
            let path = if safe_url.is_empty() || safe_url == "about:blank" {
                "/json/new".to_string()
            } else {
                format!("/json/new?{safe_url}")
            };
            let resp = http_req(port, "PUT", &path, 5000)
                .filter(|(c, _)| *c == 200)
                .or_else(|| http_req(port, "GET", &path, 5000));
            let Some((code, body)) = resp else {
                return Err("Failed to open new tab via CDP /json/new".into());
            };
            if code != 200 {
                return Err(format!("CDP /json/new returned HTTP {code}: {body}"));
            }
            let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let id = v["id"].as_str().unwrap_or("");
            let url = if !id.is_empty() && target_url != "about:blank" {
                await_opened_tab_ready(port, id, target_url)
            } else {
                v["url"].as_str().unwrap_or(target_url).to_string()
            };
            { track_agent_tab(id); Ok(format!("Opened new tab id={id} url={url} [background via CDP /json/new]")) }
        }

        "close" => {
            invalidate_discovery_cache();
            let tab = pick_tab(&tabs, tab_spec)?;
            crate::cdp_pool::evict_target(&tab.id);
            if let Some(bws) = find_devtools_browser_ws(port) {
                if let Ok(mut bsess) = WsCdp::connect(&bws, 3000) {
                    let res = bsess.call("Target.closeTarget", json!({"targetId": tab.id}));
                    bsess.close();
                    if res.is_ok() {
                        return Ok(format!(
                            "Closed tab id={} ({}) [background via CDP Target.closeTarget]",
                            tab.id, tab.title
                        ));
                    }
                }
            }
            let path = format!("/json/close/{}", tab.id);
            let Some((code, _)) = http_req(port, "GET", &path, 3000) else {
                return Err(format!("Failed to close tab {}", tab.id));
            };
            Ok(format!(
                "Closed tab id={} ({}) HTTP {code} [background via CDP /json/close]",
                tab.id, tab.title
            ))
        }

        "navigate" => {
            invalidate_discovery_cache();
            let url_str = a.get("url").and_then(|v| v.as_str()).ok_or("navigate requires 'url'")?;
            let tab = pick_tab(&tabs, tab_spec)?;
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            let nav = sess.call("Page.navigate", json!({"url": url_str}))?;
            sess.execution_context_id = None;
            if let Some(err) = nav.get("errorText").and_then(|v| v.as_str()) {
                sess.close();
                return Err(format!("Page.navigate error: {err}"));
            }
            // `[W19-01]` Record BrowserNav only AFTER Page.navigate succeeds, with exact port & tab_id.
            if !tab.url.is_empty() && tab.url != url_str {
                crate::action_journal::global_journal().record(
                    "Browser.navigate",
                    "Browser",
                    crate::action_journal::ReversibleOp::BrowserNav {
                        prev_url: tab.url.clone(),
                        port: Some(port),
                        tab_id: Some(tab.id.clone()),
                    },
                );
            }
            // Wait up to 4s for readyState AND SPA hydration (non-empty title + body text) so SPAs don't return an empty digest.
            let deadline = Instant::now() + Duration::from_secs(4);
            let mut hydrate_deadline: Option<Instant> = None;
            let mut poll_ms = 15u64;
            let mut title = String::new();
            let mut cur_url = url_str.to_string();
            const STATE_JS: &str = "(() => { const m = document.querySelector('main,[role=\"main\"]'); let ml = m ? (m.innerText||'').trim().length : 0; if (!ml && document.body) { const nc = Array.from(document.querySelectorAll('a,button,input,textarea,select,h1,h2')).filter(e => !e.closest('nav,header,footer,[role=\"navigation\"],[role=\"banner\"],[role=\"contentinfo\"],#globalnav,.globalnav')).length; if (nc >= 2) ml = (document.body.innerText||'').trim().length; } return JSON.stringify({r:document.readyState,t:(document.title||'').trim(),u:location.href||'',b:ml}); })()";
            while Instant::now() < deadline {
                if let Ok(Value::String(s)) = sess.eval_value(STATE_JS, false) {
                    if let Ok(d) = serde_json::from_str::<Value>(&s) {
                        if let Some(t) = d["t"].as_str() {
                            title = t.to_string();
                        }
                        if let Some(u) = d["u"].as_str() {
                            if !u.is_empty() {
                                cur_url = u.to_string();
                            }
                        }
                        let body_len = d["b"].as_u64().unwrap_or(0);
                        if matches!(d["r"].as_str(), Some("interactive" | "complete")) {
                            if !title.is_empty() && body_len >= 20 {
                                break;
                            }
                            let hd = *hydrate_deadline.get_or_insert_with(|| Instant::now() + Duration::from_millis(2200));
                            if Instant::now() >= hd {
                                break;
                            }
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(poll_ms));
                poll_ms = (poll_ms + 15).min(60);
            }
            let skip_digest = a.get("after_read").and_then(|v| v.as_bool()) == Some(true);
            let digest = if skip_digest {
                None
            } else {
                sess.eval_with_helpers("globalThis.__wmcp.compactDigest(15, 1200)", false)
                    .ok()
                    .and_then(|v| v.as_str().map(String::from))
                    .filter(|s| !s.is_empty())
            };
            sess.close();
            let mut msg = format!(
                "Navigated tab {} to {cur_url} (title: {title}) [background via CDP Page.navigate]",
                tab.id
            );
            if let Some(dig) = digest {
                msg.push('\n');
                msg.push_str(&dig);
            }
            Ok(msg)
        }

        "read" => {
            let tab = pick_tab(&tabs, tab_spec)?;
            check_tab_privacy(&tab.url, &tab.title, "read")?;
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            let raw = sess.eval_with_helpers("globalThis.__wmcp.readPage()", false)?;
            sess.close();
            let s = raw.as_str().ok_or("read returned non-string")?;
            let d: Value = serde_json::from_str(s).map_err(|e| format!("parse read json: {e}"))?;
            let title = d["title"].as_str().unwrap_or("");
            let url = d["url"].as_str().unwrap_or("");
            let text = d["text"].as_str().unwrap_or("");
            let fields: Vec<String> = d["fields"]
                .as_array()
                .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            Ok(format!(
                "Tab: {title} ({url}) [background via CDP Runtime.evaluate]\n\nInteractive Elements & Form Fields ({}):\n{}\n\nPage Text:\n{}",
                fields.len(),
                if fields.is_empty() { "(none)".to_string() } else { fields.join("\n") },
                text
            ))
        }

        "click" => {
            let selector = a.get("selector").and_then(|v| v.as_str()).unwrap_or("");
            let text = a.get("text").and_then(|v| v.as_str()).unwrap_or("");
            if selector.is_empty() && text.is_empty() {
                return Err("click requires 'selector' (CSS or '[id]') or 'text'".into());
            }
            let tab = pick_tab(&tabs, tab_spec)?;
            verify_optional_tab_guard(a, &tab)?;
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            let expr = format!(
                r#"(() => {{
                    const w = globalThis.__wmcp;
                    const el = w.find({sel}, {txt}, false);
                    if (!el) return JSON.stringify({{ok:false}});
                    const r = w.clickEl(el);
                    return JSON.stringify({{ok: true, x: r.x, y: r.y, desc: r.desc}});
                }})()"#,
                sel = serde_json::to_string(selector).unwrap(),
                txt = serde_json::to_string(text).unwrap(),
            );
            let res = sess.eval_with_helpers(&expr, false)?;
            let d: Value = serde_json::from_str(res.as_str().unwrap_or("{}")).unwrap_or(Value::Null);
            if !d["ok"].as_bool().unwrap_or(false) {
                sess.close();
                return Err(format!("No element matched selector='{selector}' text='{text}'"));
            }
            let x = d["x"].as_f64().unwrap_or(0.0);
            let y = d["y"].as_f64().unwrap_or(0.0);
            let desc = d["desc"].as_str().unwrap_or("");
            let skip_digest = a.get("after_read").and_then(|v| v.as_bool()) == Some(true);
            let digest = if skip_digest {
                None
            } else {
                std::thread::sleep(Duration::from_millis(120));
                match sess.eval_with_helpers("globalThis.__wmcp.compactDigest(15, 1200)", false) {
                    Ok(v) => v.as_str().map(String::from).filter(|s| !s.is_empty()),
                    Err(_) => {
                        // Click may have triggered a navigation/context swap; retry once briefly
                        std::thread::sleep(Duration::from_millis(100));
                        sess.eval_with_helpers("globalThis.__wmcp.compactDigest(15, 1200)", false)
                            .ok()
                            .and_then(|v| v.as_str().map(String::from))
                            .filter(|s| !s.is_empty())
                    }
                }
            };
            sess.close();
            let mut msg = format!(
                "Clicked ({desc}) at ({:.0},{:.0}) [background via CDP Runtime.evaluate]",
                x, y
            );
            if let Some(dig) = digest {
                msg.push('\n');
                msg.push_str(&dig);
            }
            Ok(msg)
        }

        "fill" => {
            let selector = a.get("selector").and_then(|v| v.as_str()).unwrap_or("");
            let label = a
                .get("label")
                .or_else(|| a.get("text"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let value = a.get("value").and_then(|v| v.as_str()).ok_or("fill requires 'value'")?;
            let press_enter = a.get("press_enter").and_then(|v| v.as_bool()).unwrap_or(false);
            if selector.is_empty() && label.is_empty() {
                return Err("fill requires 'selector' (CSS or '[id]') or 'label'".into());
            }
            let tab = pick_tab(&tabs, tab_spec)?;
            verify_optional_tab_guard(a, &tab)?;
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            let expr = format!(
                r#"(() => {{
                    const w = globalThis.__wmcp;
                    const el = w.find({sel}, {lbl}, true);
                    if (!el) return JSON.stringify({{ok:false}});
                    w.setInput(el, {val});
                    return JSON.stringify({{ok:true, tag: el.tagName.toLowerCase(), name: el.name || el.id || el.placeholder || ''}});
                }})()"#,
                sel = serde_json::to_string(selector).unwrap(),
                lbl = serde_json::to_string(label).unwrap(),
                val = serde_json::to_string(value).unwrap(),
            );
            let res = sess.eval_with_helpers(&expr, false)?;
            let d: Value = serde_json::from_str(res.as_str().unwrap_or("{}")).unwrap_or(Value::Null);
            if !d["ok"].as_bool().unwrap_or(false) {
                sess.close();
                return Err(format!("No input matched selector='{selector}' label='{label}'"));
            }
            if press_enter {
                let _ = sess.call_pipeline(&[
                    ("Input.dispatchKeyEvent", json!({"type": "rawKeyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "nativeVirtualKeyCode": 13})),
                    ("Input.dispatchKeyEvent", json!({"type": "char", "text": "\r"})),
                    ("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "nativeVirtualKeyCode": 13})),
                ]);
            }
            sess.close();
            Ok(format!(
                "Filled <{}> ({}) with {} chars{} [background via CDP Runtime.evaluate]",
                d["tag"].as_str().unwrap_or("input"),
                d["name"].as_str().unwrap_or(""),
                value.len(),
                if press_enter { " + Enter" } else { "" }
            ))
        }

        "select" => {
            let selector = a.get("selector").and_then(|v| v.as_str()).unwrap_or("");
            let label = a.get("label").and_then(|v| v.as_str()).unwrap_or("");
            let value = a
                .get("value")
                .or_else(|| a.get("option"))
                .and_then(|v| v.as_str())
                .ok_or("select requires 'value' (option value or visible text)")?;
            let tab = pick_tab(&tabs, tab_spec)?;
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            let expr = format!(
                r#"(() => {{
                    const el = globalThis.__wmcp.find({sel}, {lbl}, true);
                    if (!el || el.tagName !== 'SELECT') return JSON.stringify({{ok:false, err:'no <select> matched'}});
                    const want = {val}.trim().toLowerCase();
                    const opt = Array.from(el.options).find(o => o.value.toLowerCase() === want || o.text.trim().toLowerCase() === want || o.text.trim().toLowerCase().includes(want));
                    if (!opt) return JSON.stringify({{ok:false, err:'option not found', opts: Array.from(el.options).map(o => o.text.trim())}});
                    el.value = opt.value;
                    el.dispatchEvent(new Event('input', {{bubbles: true, composed: true}}));
                    el.dispatchEvent(new Event('change', {{bubbles: true, composed: true}}));
                    return JSON.stringify({{ok:true, selected: opt.text.trim(), value: opt.value}});
                }})()"#,
                sel = serde_json::to_string(selector).unwrap(),
                lbl = serde_json::to_string(label).unwrap(),
                val = serde_json::to_string(value).unwrap(),
            );
            let res = sess.eval_with_helpers(&expr, false)?;
            sess.close();
            let d: Value = serde_json::from_str(res.as_str().unwrap_or("{}")).unwrap_or(Value::Null);
            if !d["ok"].as_bool().unwrap_or(false) {
                return Err(format!("select failed: {d}"));
            }
            Ok(format!(
                "Selected '{}' (value={}) [background via CDP Runtime.evaluate]",
                d["selected"].as_str().unwrap_or(""),
                d["value"].as_str().unwrap_or("")
            ))
        }

        "check" => {
            let selector = a.get("selector").and_then(|v| v.as_str()).unwrap_or("");
            let label = a
                .get("label")
                .or_else(|| a.get("text"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let checked = a.get("checked").and_then(|v| v.as_bool()).unwrap_or(true);
            let tab = pick_tab(&tabs, tab_spec)?;
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            let expr = format!(
                r#"(() => {{
                    const el = globalThis.__wmcp.find({sel}, {lbl}, true);
                    if (!el) return JSON.stringify({{ok:false}});
                    if (Boolean(el.checked) !== {chk}) {{
                        el.checked = {chk};
                        el.dispatchEvent(new Event('input', {{bubbles: true, composed: true}}));
                        el.dispatchEvent(new Event('change', {{bubbles: true, composed: true}}));
                    }}
                    return JSON.stringify({{ok:true, checked: Boolean(el.checked), name: el.name || el.id || ''}});
                }})()"#,
                sel = serde_json::to_string(selector).unwrap(),
                lbl = serde_json::to_string(label).unwrap(),
                chk = if checked { "true" } else { "false" },
            );
            let res = sess.eval_with_helpers(&expr, false)?;
            sess.close();
            let d: Value = serde_json::from_str(res.as_str().unwrap_or("{}")).unwrap_or(Value::Null);
            if !d["ok"].as_bool().unwrap_or(false) {
                return Err(format!("No checkbox/radio matched selector='{selector}' label='{label}'"));
            }
            Ok(format!(
                "Set checked={} on ({}) [background via CDP Runtime.evaluate]",
                d["checked"].as_bool().unwrap_or(checked),
                d["name"].as_str().unwrap_or("")
            ))
        }

        "upload" => {
            let selector = a
                .get("selector")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("input[type=\"file\"]");
            let file_path = a
                .get("file")
                .or_else(|| a.get("path"))
                .or_else(|| a.get("value"))
                .and_then(|v| v.as_str())
                .ok_or("upload requires 'file' (local file path to attach)")?;
            let abs = std::fs::canonicalize(Path::new(file_path))
                .map_err(|e| format!("upload file not found '{file_path}': {e}"))?;
            // Strip Windows verbatim \\?\ prefix which Chrome's DOM.setFileInputFiles dislikes
            let clean_path = abs
                .to_string_lossy()
                .trim_start_matches(r"\\?\")
                .to_string();

            // Translate [N] shorthand to [data-wmcp-id="N"]
            let css_sel = if let Some(inner) = selector.trim().strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                if inner.chars().all(|c| c.is_ascii_digit()) {
                    format!(r#"[data-wmcp-id="{inner}"]"#)
                } else {
                    selector.to_string()
                }
            } else {
                selector.to_string()
            };

            let tab = pick_tab(&tabs, tab_spec)?;
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            let mut uploaded = false;
            if sess.ensure_helpers().is_ok() {
                let find_expr = format!(
                    "globalThis.__wmcp.find({sel}, '', true)",
                    sel = serde_json::to_string(&css_sel).unwrap()
                );
                if let Ok(Some(oid)) = sess.eval_object_id(&find_expr) {
                    if sess
                        .call("DOM.setFileInputFiles", json!({"objectId": oid, "files": [&clean_path]}))
                        .is_ok()
                    {
                        uploaded = true;
                    }
                }
            }
            if !uploaded {
                let _ = sess.ensure_domain(crate::cdp_pool::DOMAIN_DOM, "DOM.enable");
                let doc = sess.call("DOM.getDocument", json!({"depth": -1, "pierce": true}))?;
                let root_id = doc["root"]["nodeId"].as_i64().ok_or("DOM.getDocument returned no root nodeId")?;
                let q = sess.call("DOM.querySelector", json!({"nodeId": root_id, "selector": css_sel}))?;
                let node_id = q["nodeId"].as_i64().unwrap_or(0);
                if node_id == 0 {
                    sess.close();
                    return Err(format!("No file input matched selector '{css_sel}'"));
                }
                sess.call("DOM.setFileInputFiles", json!({"nodeId": node_id, "files": [clean_path]}))?;
            }
            sess.close();
            Ok(format!(
                "Attached file '{clean_path}' to '{css_sel}' [background via CDP DOM.setFileInputFiles]"
            ))
        }

        "wait_for" => {
            let selector = a.get("selector").and_then(|v| v.as_str()).unwrap_or("");
            let text = a.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let is_change = is_wait_for_change_mode(selector, text);
            let timeout_ms = resolve_wait_for_timeout_ms(a, is_change);
            let tab = pick_tab(&tabs, tab_spec)?;
            let mut sess = WsCdp::connect(&tab.ws, timeout_ms + 5000)?;
            let start = Instant::now();
            let (expr, _) = build_wait_for_js(selector, text, timeout_ms);
            let raw = sess.eval_with_helpers(&expr, true)?;
            sess.close();
            let d: Value = serde_json::from_str(raw.as_str().unwrap_or("{}")).unwrap_or(Value::Null);
            if is_change {
                let added = d["added"].as_str().unwrap_or("");
                let digest = d["digest"].as_str().unwrap_or("");
                if d["ok"].as_bool().unwrap_or(false) {
                    let mut out = format!(
                        "New content detected in {}ms [background via CDP MutationObserver]\n[new_text]\n{added}",
                        start.elapsed().as_millis()
                    );
                    if !digest.is_empty() {
                        out.push('\n');
                        out.push_str(digest);
                    }
                    Ok(out)
                } else {
                    let mut err_msg = format!("wait_for change timed out after {timeout_ms}ms");
                    if !digest.is_empty() {
                        err_msg.push('\n');
                        err_msg.push_str(digest);
                    }
                    Err(err_msg)
                }
            } else if d["ok"].as_bool().unwrap_or(false) {
                Ok(format!(
                    "Condition matched in {}ms (selector='{selector}', text='{text}') [background via CDP MutationObserver]",
                    start.elapsed().as_millis()
                ))
            } else {
                Err(format!(
                    "wait_for timed out after {timeout_ms}ms (selector='{selector}', text='{text}')"
                ))
            }
        }

        "eval" => {
            let js = a
                .get("js")
                .or_else(|| a.get("expression"))
                .and_then(|v| v.as_str())
                .ok_or("eval requires 'js'")?;
            let tab = pick_tab(&tabs, tab_spec)?;
            check_tab_privacy(&tab.url, &tab.title, "eval")?;
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            let val = sess.eval_value(js, true)?;
            sess.close();
            let out = match val {
                Value::String(s) => s,
                other => serde_json::to_string_pretty(&other).unwrap_or_else(|_| other.to_string()),
            };
            Ok(format!("{out}\n[background via CDP Runtime.evaluate]"))
        }

        "form_inspect" => {
            let tab = pick_tab(&tabs, tab_spec)?;
            check_tab_privacy(&tab.url, &tab.title, "form_inspect")?;
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            let js = r#"(() => {
                const w = globalThis.__wmcp;
                const fields = [];
                const matched = [];
                const roots = w.allRoots(document);
                for (const root of roots) {
                    const scope = root === document ? 'doc' : (root instanceof ShadowRoot ? 'shadow' : 'iframe');
                    const labelFor = new Map();
                    try {
                        for (const l of root.querySelectorAll('label[for]')) {
                            const f = l.getAttribute('for');
                            if (f && !labelFor.has(f)) labelFor.set(f, (l.innerText || l.textContent || '').trim());
                        }
                    } catch (_) {}
                    let els = [];
                    try { els = root.querySelectorAll('input,select,textarea,[role="combobox"]'); } catch (_) {}
                    for (const el of els) {
                        if (el.type === 'hidden') continue;
                        if (el.type !== 'file' && !w.isVis(el)) continue;
                        const idx = matched.length;
                        let lbl = el.getAttribute('aria-label') || '';
                        if (!lbl && el.id && labelFor.has(el.id)) lbl = labelFor.get(el.id);
                        if (!lbl) {
                            const p = el.closest ? el.closest('label') : null;
                            if (p) lbl = (p.innerText || p.textContent || '').trim();
                        }
                        const name = (lbl || el.placeholder || el.name || el.id || '').trim().replace(/\s+/g, ' ');
                        const tag = el.tagName.toLowerCase();
                        const role = (el.getAttribute('role') || '').toLowerCase();
                        const typ = role === 'combobox' ? 'combobox' : (tag === 'input' ? (el.type || 'text') : tag);
                        const val = (typ === 'checkbox' || typ === 'radio') ? String(el.checked) : String(el.value !== undefined ? el.value : (el.textContent || '').trim());
                        const err = (el.validationMessage || (el.getAttribute('aria-invalid') === 'true' ? 'aria-invalid' : '')).trim();
                        const opts = tag === 'select' ? Array.from(el.options).slice(0, 15).map(o => o.text.trim()) : [];
                        matched.push(el);
                        fields.push({id: idx, scope, tag, type: typ, label: name, name: el.name || '', required: Boolean(el.required || el.getAttribute('aria-required') === 'true'), value: val, error: err, options: opts});
                    }
                }
                w.idMap.clear();
                for (let i = 0; i < matched.length; i++) {
                    const k = String(i);
                    matched[i].setAttribute('data-wmcp-id', k);
                    w.idMap.set(k, matched[i]);
                }
                return JSON.stringify({title: document.title, url: location.href, roots: roots.length, count: fields.length, fields});
            })()"#;
            let raw = sess.eval_with_helpers(js, false)?;
            sess.close();
            let d: Value = serde_json::from_str(raw.as_str().unwrap_or("{}")).unwrap_or(Value::Null);
            let mut out = vec![format!(
                "Form Inspection: {} ({}) - {} fields [background via CDP Runtime.evaluate]",
                d["title"].as_str().unwrap_or(""),
                d["url"].as_str().unwrap_or(""),
                d["count"].as_u64().unwrap_or(0)
            )];
            if let Some(arr) = d["fields"].as_array() {
                for f in arr {
                    let req = if f["required"].as_bool().unwrap_or(false) { " *REQUIRED*" } else { "" };
                    let err = f["error"].as_str().unwrap_or("");
                    let err_s = if err.is_empty() { String::new() } else { format!(" [ERROR: {err}]") };
                    let opts = f["options"].as_array().filter(|o| !o.is_empty()).map(|o| {
                        let s: Vec<&str> = o.iter().filter_map(|x| x.as_str()).collect();
                        format!(" options=[{}]", s.join(", "))
                    }).unwrap_or_default();
                    out.push(format!(
                        "[{}] <{}> \"{}\" value={:?}{}{}{}",
                        f["id"].as_u64().unwrap_or(0),
                        f["type"].as_str().unwrap_or(""),
                        f["label"].as_str().unwrap_or(""),
                        f["value"].as_str().unwrap_or(""),
                        req,
                        opts,
                        err_s
                    ));
                }
            }
            Ok(out.join("\n"))
        }

        "form_fill" => {
            let fields_obj = a
                .get("fields")
                .and_then(|v| v.as_object())
                .ok_or("form_fill requires 'fields' (JSON object mapping label/selector -> value)")?;
            let skip_missing = a.get("skip_if_missing_required").and_then(|v| v.as_bool()).unwrap_or(false);
            let tab = pick_tab(&tabs, tab_spec)?;
            verify_optional_tab_guard(a, &tab)?;
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            let fields_json = serde_json::to_string(fields_obj).unwrap();
            let js = format!("globalThis.__wmcp.formFill({fields_json}).then(r => JSON.stringify(r))");
            let raw = sess.eval_with_helpers(&js, true)?;
            sess.close();
            let d: Value = serde_json::from_str(raw.as_str().unwrap_or("{}")).unwrap_or(Value::Null);
            format_and_verify_form_fill_result(fields_obj, &d, skip_missing)
        }

        "configure_autonomy" => {
            let tab = pick_tab(&tabs, tab_spec)?;
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            let mut applied = Vec::new();
            let dl_dir = a
                .get("download_dir")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| std::env::temp_dir().join("wmcp_downloads").to_string_lossy().to_string());
            let _ = std::fs::create_dir_all(&dl_dir);
            let accept_confirm = a.get("accept_confirm").and_then(|v| v.as_bool()).unwrap_or(false);
            let guard_js = format!(r#"(() => {{
                window.__wmcpAutoDialogs = window.__wmcpAutoDialogs || [];
                window.__wmcpAcceptConfirm = {accept_confirm};
                window.alert = (m) => {{ window.__wmcpAutoDialogs.push({{type:'alert', msg:String(m||'')}}); }};
                window.confirm = (m) => {{ window.__wmcpAutoDialogs.push({{type:'confirm', msg:String(m||''), accepted: window.__wmcpAcceptConfirm}}); return window.__wmcpAcceptConfirm; }};
                window.prompt = (m, d) => {{ window.__wmcpAutoDialogs.push({{type:'prompt', msg:String(m||'')}}); return null; }};
                Object.defineProperty(window, 'onbeforeunload', {{ configurable: true, get: () => null, set: () => {{}} }});
                const origAdd = window.addEventListener.bind(window);
                window.addEventListener = function(type, listener, opts) {{
                    if (String(type).toLowerCase() === 'beforeunload') return;
                    return origAdd(type, listener, opts);
                }};
                return 'installed';
            }})()"#);
            // Pipeline all autonomy setup commands in a single WebSocket flush instead of 8 sequential round-trips.
            let mut batch: Vec<(&str, Value)> = vec![
                ("Browser.setPermission", json!({"permission": {"name": "notifications"}, "setting": "denied"})),
                ("Browser.setPermission", json!({"permission": {"name": "geolocation"}, "setting": "denied"})),
                ("Browser.setPermission", json!({"permission": {"name": "midi"}, "setting": "denied"})),
                ("Browser.setPermission", json!({"permission": {"name": "backgroundSync"}, "setting": "denied"})),
                ("Page.setDownloadBehavior", json!({"behavior": "allow", "downloadPath": dl_dir})),
            ];
            let need_page = (sess.enabled_domains & crate::cdp_pool::DOMAIN_PAGE) == 0;
            if need_page {
                batch.push(("Page.enable", json!({})));
            }
            batch.push(("Page.addScriptToEvaluateOnNewDocument", json!({"source": guard_js})));
            batch.push(("Runtime.evaluate", json!({"expression": guard_js, "returnByValue": true})));
            if sess.call_pipeline(&batch).is_ok() {
                if need_page {
                    sess.enabled_domains |= crate::cdp_pool::DOMAIN_PAGE;
                }
                for perm in ["notifications", "geolocation", "midi", "backgroundSync"] {
                    applied.push(format!("deny:{perm}"));
                }
                applied.push(format!("downloads:{dl_dir}"));
            } else {
                // Fallback individually if browser rejects one permission (e.g. Browser.setPermission on older builds)
                for perm in ["notifications", "geolocation", "midi", "backgroundSync"] {
                    if sess.call("Browser.setPermission", json!({"permission": {"name": perm}, "setting": "denied"})).is_ok() {
                        applied.push(format!("deny:{perm}"));
                    }
                }
                if sess.call("Page.setDownloadBehavior", json!({"behavior": "allow", "downloadPath": dl_dir})).is_ok() {
                    applied.push(format!("downloads:{dl_dir}"));
                }
                let _ = sess.ensure_domain(crate::cdp_pool::DOMAIN_PAGE, "Page.enable");
                let _ = sess.call("Page.addScriptToEvaluateOnNewDocument", json!({"source": guard_js}));
                let _ = sess.eval_value(&guard_js, false);
            }
            applied.push(format!("dialogs:alert_dismissed,confirm_{},no_beforeunload", if accept_confirm { "accepted(opt-in)" } else { "cancelled" }));
            sess.close();
            Ok(format!(
                "Autonomy configured on tab '{}' ({}) [{}]",
                tab.title,
                tab.url,
                applied.join(", ")
            ))
        }

        "detect_blockers" => {
            let tab = pick_tab(&tabs, tab_spec)?;
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            let js = r#"(() => {
                    const w = globalThis.__wmcp;
                    const c = {};
                    const blockers = [];
                    const txt = (document.body ? (document.body.innerText || '') : '').toLowerCase();
                    const html = (document.documentElement ? document.documentElement.innerHTML : '').toLowerCase();
                    const captchaHits = [];
                    if (html.includes('g-recaptcha') || html.includes('recaptcha/api') || w.queryAll('iframe[src*="recaptcha"]', c).length) captchaHits.push('reCAPTCHA');
                    if (html.includes('h-captcha') || html.includes('hcaptcha.com') || w.queryAll('iframe[src*="hcaptcha"]', c).length) captchaHits.push('hCaptcha');
                    if (html.includes('cf-turnstile') || html.includes('challenges.cloudflare.com')) captchaHits.push('Cloudflare Turnstile');
                    if (html.includes('arkoselabs') || html.includes('funcaptcha')) captchaHits.push('Arkose/FunCaptcha');
                    if (txt.includes('verify you are human') || txt.includes('i am not a robot')) captchaHits.push('human-verification-text');
                    if (captchaHits.length) blockers.push({kind: 'captcha', action: 'SKIP_OR_HUMAN', details: captchaHits.join(', ')});

                    const cookieEls = w.queryAll('[id*="cookie" i],[class*="cookie" i],[id*="consent" i],[class*="consent" i],[aria-label*="cookie" i]', c);
                    const visCookie = cookieEls.filter(el => w.isVis(el) && el.offsetHeight > 0);
                    if (visCookie.length) blockers.push({kind: 'cookie_banner', action: 'SAFE_DISMISS', details: `${visCookie.length} visible element(s)`});

                    if (txt.includes('are you still there') || txt.includes('session is about to expire') || txt.includes('keep working')) {
                        blockers.push({kind: 'idle_modal', action: 'SAFE_DISMISS', details: 'session keep-alive prompt'});
                    }

                    const pwInputs = w.queryAll('input[type="password"]', c).filter(el => getComputedStyle(el).display !== 'none');
                    if (pwInputs.length && (txt.includes('sign in') || txt.includes('log in') || txt.includes('session expired'))) {
                        blockers.push({kind: 'login_wall', action: 'AUTH_REQUIRED', details: `${pwInputs.length} password field(s)`});
                    }
                    return JSON.stringify({title: document.title, url: location.href, blockers});
                })()"#;
            let raw = sess.eval_with_helpers(js, false)?;
            sess.close();
            let d: Value = serde_json::from_str(raw.as_str().unwrap_or("{}")).unwrap_or(Value::Null);
            let arr = d["blockers"].as_array().cloned().unwrap_or_default();
            if arr.is_empty() {
                return Ok(format!(
                    "No blockers detected on {} ({}).",
                    d["title"].as_str().unwrap_or(""),
                    d["url"].as_str().unwrap_or("")
                ));
            }
            let mut lines = vec![format!(
                "Blockers detected ({}) on {} ({}):",
                arr.len(),
                d["title"].as_str().unwrap_or(""),
                d["url"].as_str().unwrap_or("")
            )];
            for b in &arr {
                let kind = b["kind"].as_str().unwrap_or("unknown");
                let act = b["action"].as_str().unwrap_or("");
                let det = b["details"].as_str().unwrap_or("");
                if kind == "captcha" {
                    lines.push(format!("  - BLOCKER [captcha] ({det}) -> {act}: DO NOT BYPASS; skip or hand off to human."));
                } else {
                    lines.push(format!("  - BLOCKER [{kind}] ({det}) -> {act}"));
                }
            }
            Ok(lines.join("
"))
        }

        "dismiss_blockers" => {
            let tab = pick_tab(&tabs, tab_spec)?;
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            let js = r#"(() => {
                    const w = globalThis.__wmcp;
                    const html = (document.documentElement ? document.documentElement.innerHTML : '').toLowerCase();
                    if (html.includes('g-recaptcha') || html.includes('h-captcha') || html.includes('cf-turnstile') || html.includes('recaptcha/api')) {
                        return JSON.stringify({captcha: true, dismissed: []});
                    }
                    const dismissed = [];
                    const rejectLabels = ['reject all', 'reject', 'decline all', 'decline', 'deny', 'necessary only', 'only necessary', 'essential only', 'only essential', 'no thanks', 'close', 'dismiss'];
                    const idleLabels = ['continue session', 'yes, keep working', 'stay signed in'];
                    const idleText = (document.body ? (document.body.innerText || '') : '').toLowerCase();
                    const idleModal = idleText.includes('are you still there') || idleText.includes('session is about to expire') || idleText.includes('keep working');
                    for (const btn of w.queryAll('button,a,[role="button"]')) {
                        if (!w.isVis(btn) || btn.offsetHeight === 0) continue;
                        const label = (btn.innerText || btn.getAttribute('aria-label') || '').trim().toLowerCase();
                        if (!label || label.length > 40) continue;
                        const inCookie = Boolean(btn.closest('[id*="cookie" i],[class*="cookie" i],[id*="consent" i],[class*="consent" i],[aria-label*="cookie" i]'));
                        const inDialog = Boolean(btn.closest('[role="dialog"],[role="alertdialog"]'));
                        const okCookie = inCookie && rejectLabels.some(s => label === s || label.startsWith(s));
                        const okIdle = inDialog && idleModal && idleLabels.some(s => label === s || label.startsWith(s));
                        if (okCookie || okIdle) {
                            btn.click();
                            dismissed.push(label);
                        }
                    }
                    return JSON.stringify({captcha: false, dismissed});
                })()"#;
            let raw = sess.eval_with_helpers(js, false)?;
            sess.close();
            let d: Value = serde_json::from_str(raw.as_str().unwrap_or("{}")).unwrap_or(Value::Null);
            if d["captcha"].as_bool().unwrap_or(false) {
                return Ok("CAPTCHA detected: refused to dismiss/bypass. Skip this page or hand off to human.".into());
            }
            let dismissed: Vec<&str> = d["dismissed"]
                .as_array()
                .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default();
            if dismissed.is_empty() {
                Ok("No dismissible cookie/idle banners found (cookie banners are only declined, never accepted).".into())
            } else {
                Ok(format!("Dismissed {} banner(s): {}", dismissed.len(), dismissed.join(", ")))
            }
        }

        "smart_read" => {
            let tab = pick_tab(&tabs, tab_spec)?;
            check_tab_privacy(&tab.url, &tab.title, "smart_read")?;
            let compact = a.get("compact").and_then(|v| v.as_bool()).unwrap_or(false);
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            let expr = if compact {
                "globalThis.__wmcp.smartRead(true)"
            } else {
                "globalThis.__wmcp.smartRead(false)"
            };
            let v = sess.eval_with_helpers(expr, false)?;
            sess.close();
            let out = v.as_str().unwrap_or("{}").to_string();
            let mode = if compact { "compact" } else { "full" };
            let diff_opt_out = a.get("diff").and_then(|v| v.as_bool()) == Some(false)
                || a.get("diff")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case("false") || s.eq_ignore_ascii_case("full"));
            let cache_key = format!("{}|{}|{}", tab.id, tab.url, compact);
            if let Ok(mut cache) = global_tab_dom_cache().lock() {
                let delta = cache.diff_and_update(&cache_key, &out);
                if !diff_opt_out && delta.is_delta && delta.saved_pct >= 20 {
                    return Ok(format!(
                        "[smart_read diff | {mode} | lines={} | saved={}% | signed-in CDP :{port}]\n{}",
                        delta.changed_lines, delta.saved_pct, delta.output
                    ));
                }
            }
            Ok(format!("[smart_read | {mode} | signed-in CDP :{port}]\n{out}"))
        }

        "multi_tab_extract" => {
            let t0 = std::time::Instant::now();
            let close_after = a.get("close_after").and_then(|v| v.as_bool()).unwrap_or(false);
            let wait_ms = a.get("wait_ms").and_then(|v| v.as_u64()).unwrap_or(900).clamp(100, 5000);
            let urls: Vec<String> = a
                .get("urls")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str().map(str::to_string)).take(6).collect())
                .unwrap_or_default();

            let mut target_tabs: Vec<TabInfo> = Vec::new();
            let mut opened_ids: Vec<String> = Vec::new();
            if !urls.is_empty() {
                if let Some(bws) = find_devtools_browser_ws(port) {
                    if let Ok(mut bsess) = WsCdp::connect(&bws, 5000) {
                        let reqs: Vec<(&str, Value)> = urls
                            .iter()
                            .map(|u| ("Target.createTarget", json!({"url": u, "background": true})))
                            .collect();
                        if let Ok(responses) = bsess.call_pipeline(&reqs) {
                            for (u, res) in urls.iter().zip(responses.into_iter()) {
                                if let Some(tid) = res["targetId"].as_str() {
                                    track_agent_tab(tid);
                                    opened_ids.push(tid.to_string());
                                    target_tabs.push(TabInfo {
                                        id: tid.to_string(),
                                        title: String::new(),
                                        url: u.clone(),
                                        ws: format!("{bws}#target={tid}"),
                                    });
                                }
                            }
                        }
                        bsess.close();
                    }
                }
                if opened_ids.is_empty() {
                    for u in &urls {
                        let enc = url::form_urlencoded::byte_serialize(u.as_bytes()).collect::<String>();
                        let path = format!("/json/new?{enc}");
                        let resp = http_req(port, "PUT", &path, 5000)
                            .filter(|(c, _)| *c == 200)
                            .or_else(|| http_req(port, "GET", &path, 5000).filter(|(c, _)| *c == 200));
                        if let Some((_, body)) = resp {
                            if let Ok(v) = serde_json::from_str::<Value>(&body) {
                                if let (Some(id), Some(ws)) = (v["id"].as_str(), v["webSocketDebuggerUrl"].as_str()) {
                                    track_agent_tab(id);
                                    opened_ids.push(id.to_string());
                                    target_tabs.push(TabInfo {
                                        id: id.to_string(),
                                        title: v["title"].as_str().unwrap_or("").to_string(),
                                        url: v["url"].as_str().unwrap_or(u).to_string(),
                                        ws: ws.to_string(),
                                    });
                                }
                            }
                        }
                    }
                }
                if !opened_ids.is_empty() {
                    invalidate_discovery_cache();
                    std::thread::sleep(std::time::Duration::from_millis(wait_ms));
                }
            } else {
                target_tabs = tabs.iter().take(6).cloned().collect();
            }

            let extract_js = r#"(() => {
                const root = document.querySelector('main, article, [role="main"], #dp, #search') || document.body;
                let text = '';
                if (root) {
                    const skip = new Set(['SCRIPT','STYLE','NOSCRIPT','SVG','NAV','FOOTER','ASIDE']);
                    const w = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
                        acceptNode(n) {
                            let p = n.parentElement;
                            while (p && p !== root) {
                                if (skip.has(p.tagName) || p.hidden || p.getAttribute('aria-hidden') === 'true') return NodeFilter.FILTER_REJECT;
                                p = p.parentElement;
                            }
                            return n.nodeValue && n.nodeValue.trim() ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_SKIP;
                        }
                    });
                    const parts = [];
                    let len = 0;
                    while (w.nextNode() && len < 780) {
                        const chunk = w.currentNode.nodeValue.replace(/\s+/g, ' ').trim();
                        if (chunk) { parts.push(chunk); len += chunk.length + 1; }
                    }
                    text = parts.join(' ').slice(0, 700);
                }
                const headings = Array.from(document.querySelectorAll('h1, h2'))
                    .slice(0, 5)
                    .map(h => (h.innerText || '').trim().replace(/\s+/g, ' '))
                    .filter(Boolean);
                const prices = Array.from(new Set((text.match(/\$\d[\d,]*(?:\.\d{2})?/g) || []))).slice(0, 6);
                return JSON.stringify({ title: document.title, url: location.href, headings, prices, text_preview: text });
            })()"#;

            // True parallel extraction across all target tabs via std::thread::scope
            let results: Vec<Value> = std::thread::scope(|s| {
                let handles: Vec<_> = target_tabs
                    .iter()
                    .map(|t| {
                        s.spawn(move || {
                            match WsCdp::connect(&t.ws, 8000).and_then(|mut sess| {
                                let v = sess.eval_value(extract_js, false);
                                sess.close();
                                v
                            }) {
                                Ok(v) => v
                                    .as_str()
                                    .and_then(|st| serde_json::from_str::<Value>(st).ok())
                                    .unwrap_or_else(|| json!({"title": t.title, "url": t.url, "raw": v})),
                                Err(e) => json!({"title": t.title, "url": t.url, "error": e}),
                            }
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or_else(|_| json!({"error": "tab worker panicked"})))
                    .collect()
            });

            if close_after && !opened_ids.is_empty() {
                for id in &opened_ids {
                    crate::cdp_pool::evict_target(id);
                }
                if let Some(bws) = find_devtools_browser_ws(port) {
                    if let Ok(mut bsess) = WsCdp::connect(&bws, 3000) {
                        let reqs: Vec<(&str, Value)> = opened_ids
                            .iter()
                            .map(|id| ("Target.closeTarget", json!({"targetId": id})))
                            .collect();
                        let _ = bsess.call_pipeline(&reqs);
                        bsess.close();
                    }
                } else {
                    for id in &opened_ids {
                        let _ = http_req(port, "GET", &format!("/json/close/{id}"), 3000);
                    }
                }
            }

            Ok(format!(
                "[multi_tab_extract: {} tabs parallel in {}ms | CDP :{port}]\n{}",
                results.len(),
                t0.elapsed().as_millis(),
                serde_json::to_string_pretty(&results).unwrap_or_else(|_| "[]".into())
            ))
        }

        "wait_for_human_gate" => {
            // Seamless 2FA / MFA / CAPTCHA / Passkey gate waiter:
            // brings the tab forward (optional) and polls every 300ms until the gate clears, then returns post-gate state.
            let tab = pick_tab(&tabs, tab_spec)?;
            let timeout_ms = a.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(90_000).clamp(1_000, 180_000);
            let bring_front = a.get("bring_to_front").and_then(|v| v.as_bool()).unwrap_or(true);
            let mut sess = WsCdp::connect(&tab.ws, 10_000)?;
            if bring_front {
                let _ = sess.call("Page.bringToFront", json!({}));
            }
            let check_js = r#"(() => {
                const txt = (document.body?.innerText || '').toLowerCase();
                const html = (document.documentElement?.innerHTML || '').toLowerCase();
                const hasCaptcha = html.includes('g-recaptcha') || html.includes('h-captcha') || html.includes('cf-turnstile') || html.includes('arkoselabs') || txt.includes('verify you are human') || txt.includes('i am not a robot');
                const has2fa = Boolean(document.querySelector('input[autocomplete="one-time-code"], input[name*="otp" i], input[name*="2fa" i], input[name*="mfa" i], input[name*="totp" i]'))
                    || /two-factor|2-step|verification code|authenticator app|approve sign.?in|enter the code/i.test(txt);
                return JSON.stringify({ url: location.href, title: document.title, hasCaptcha, has2fa });
            })()"#;
            let t0 = Instant::now();
            let start_state = sess.eval_value(check_js, false).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
            let start_url = serde_json::from_str::<Value>(&start_state).ok().and_then(|v| v["url"].as_str().map(str::to_string)).unwrap_or_default();
            let deadline = t0 + Duration::from_millis(timeout_ms);
            let mut cleared = false;
            let mut final_state = start_state.clone();
            while Instant::now() < deadline {
                if let Ok(v) = sess.eval_value(check_js, false) {
                    if let Some(s) = v.as_str() {
                        final_state = s.to_string();
                        if let Ok(obj) = serde_json::from_str::<Value>(s) {
                            let hc = obj["hasCaptcha"].as_bool().unwrap_or(false);
                            let h2 = obj["has2fa"].as_bool().unwrap_or(false);
                            let cur_u = obj["url"].as_str().unwrap_or("");
                            if (!hc && !h2) || (!start_url.is_empty() && cur_u != start_url && !hc && !h2) {
                                cleared = true;
                                break;
                            }
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            sess.close();
            if cleared {
                Ok(format!("[human_gate_cleared in {}ms | CDP :{port}]\n{final_state}", t0.elapsed().as_millis()))
            } else {
                Err(format!("Human gate (CAPTCHA/2FA) still active after {}ms: {final_state}", t0.elapsed().as_millis()))
            }
        }

        "autofill_login" => {
            let tab = pick_tab(&tabs, tab_spec)?;
            let submit = a.get("submit").and_then(|v| v.as_bool()).unwrap_or(false);
            let mut sess = WsCdp::connect(&tab.ws, 10000)?;
            let locate_js = r#"(() => {
                const pw = document.querySelector('input[type="password"]');
                const user = document.querySelector('input[type="email"], input[autocomplete="username"], input[name*="email" i], input[name*="user" i]');
                const target = pw || user;
                if (!target) return JSON.stringify({found:false});
                target.scrollIntoView({block:'center', behavior:'instant'});
                const r = target.getBoundingClientRect();
                let pwLen = pw ? (pw.value || '').length : 0;
                let userLen = user ? (user.value || '').length : 0;
                let autofilled = false;
                try { autofilled = Boolean((pw && pw.matches(':-webkit-autofill')) || (user && user.matches(':-webkit-autofill'))); } catch (_) {}
                return JSON.stringify({found:true, x: r.left + r.width/2, y: r.top + r.height/2, has_pw: Boolean(pw), pw_filled: pwLen > 0, user_filled: userLen > 0, autofilled});
            })()"#;
            let info_v = sess.eval_value(locate_js, false)?;
            let info: Value = serde_json::from_str(info_v.as_str().unwrap_or("{}")).unwrap_or_default();
            if !info["found"].as_bool().unwrap_or(false) {
                return Ok("No login form detected on this tab (may already be signed in).".into());
            }
            let x = info["x"].as_f64().unwrap_or(0.0);
            let y = info["y"].as_f64().unwrap_or(0.0);
            if x > 0.0 && y > 0.0 {
                let _ = sess.call_pipeline(&[
                    ("Input.dispatchMouseEvent", json!({"type":"mousePressed","x":x,"y":y,"button":"left","clickCount":1})),
                    ("Input.dispatchMouseEvent", json!({"type":"mouseReleased","x":x,"y":y,"button":"left","clickCount":1})),
                ]);
                std::thread::sleep(Duration::from_millis(120));
            }
            let after_v = sess.eval_value(locate_js, false)?;
            let after: Value = serde_json::from_str(after_v.as_str().unwrap_or("{}")).unwrap_or_default();
            let ready = after["pw_filled"].as_bool().unwrap_or(false) || after["autofilled"].as_bool().unwrap_or(false);
            let mut submitted = false;
            if submit && ready {
                let sub_js = r#"(() => {
                    const btn = Array.from(document.querySelectorAll('button[type="submit"], input[type="submit"], button'))
                        .find(b => b.offsetParent !== null && /sign\s*in|log\s*in|continue|next|submit/i.test((b.innerText || b.value || '').trim()));
                    if (!btn) return false;
                    btn.click();
                    return true;
                })()"#;
                submitted = matches!(sess.eval_value(sub_js, false), Ok(Value::Bool(true)));
            }
            Ok(format!(
                "autofill_login: form_found=true user_filled={} pw_filled={} chrome_autofill={} submitted={} (passwords kept private in Chrome)",
                after["user_filled"].as_bool().unwrap_or(false),
                after["pw_filled"].as_bool().unwrap_or(false),
                after["autofilled"].as_bool().unwrap_or(false),
                submitted
            ))
        }

        "burst" => {
            crate::interrupt::check_interrupt()?;
            let steps = a
                .get("steps")
                .and_then(|v| v.as_array())
                .ok_or("burst requires 'steps' array of {action, selector?, text?, value?, js?, timeout_ms?}")?;
            if steps.is_empty() {
                return Err("burst 'steps' cannot be empty".into());
            }
            let tab = pick_tab(&tabs, tab_spec)?;
            let t0 = std::time::Instant::now();
            let mut log_lines = Vec::with_capacity(steps.len() + 1);
            let mut ok_n = 0usize;
            if let Some((body, is_async, extra_wait_ms)) = build_fused_burst_js(steps) {
                let mut sess = WsCdp::connect(&tab.ws, (10_000 + extra_wait_ms).min(130_000))?;
                match sess.eval_with_helpers(&body, is_async) {
                    Ok(Value::String(s)) => {
                        if let Ok(arr) = serde_json::from_str::<Vec<Value>>(&s) {
                            for item in arr {
                                let idx = item["i"].as_u64().unwrap_or(0) as usize;
                                let act = item["act"].as_str().unwrap_or("");
                                let ms = item["ms"].as_u64().unwrap_or(0);
                                let msg = item["msg"].as_str().unwrap_or("");
                                let cap = if matches!(act, "wait_for" | "read" | "smart_read") { 800 } else { 140 };
                                let short: String = msg.chars().take(cap).collect();
                                if item["ok"].as_bool().unwrap_or(false) {
                                    ok_n += 1;
                                    log_lines.push(format!("[{}] OK {act} ({ms}ms): {short}", idx + 1));
                                } else {
                                    log_lines.push(format!("[{}] ERR {act} ({ms}ms): {short}", idx + 1));
                                    break;
                                }
                            }
                        }
                    }
                    Ok(_) => log_lines.push("[1] ERR burst: non-string fused result".into()),
                    Err(e) => log_lines.push(format!("[1] ERR burst: {e}")),
                }
                sess.close();
            } else {
                let mut sess = WsCdp::connect(&tab.ws, 15_000)?;
                for (i, stp) in steps.iter().enumerate() {
                    if let Err(abort_msg) = crate::interrupt::check_interrupt() {
                        log_lines.push(format!("[{}] ABORTED: {abort_msg}", i + 1));
                        break;
                    }
                    let s0 = std::time::Instant::now();
                    let act = stp.get("action").and_then(|v| v.as_str()).unwrap_or("");
                    let sel = stp.get("selector").and_then(|v| v.as_str()).unwrap_or("");
                    let txt = stp.get("label").or_else(|| stp.get("text")).and_then(|v| v.as_str()).unwrap_or("");
                    let val = stp.get("value").or_else(|| stp.get("option")).and_then(|v| v.as_str()).unwrap_or("");
                    let step_res: Result<String, String> = match act {
                        "click" => {
                            let js = format!(
                                r#"(() => {{
                                    const w = globalThis.__wmcp;
                                    const el = w.find({sel_j}, {txt_j}, false);
                                    if (!el) return JSON.stringify({{ok:false, err:'not found'}});
                                    w.clickEl(el);
                                    return JSON.stringify({{ok:true, tag:el.tagName, healed: Boolean({sel_j} && !document.querySelector({sel_j}))}});
                                }})()"#,
                                sel_j = serde_json::to_string(sel).unwrap(),
                                txt_j = serde_json::to_string(txt).unwrap(),
                            );
                            sess.eval_with_helpers(&js, false).map(|v| v.as_str().unwrap_or("ok").to_string())
                        }
                        "fill" => {
                            let js = format!(
                                r#"(() => {{
                                    const w = globalThis.__wmcp;
                                    const el = w.find({sel_j}, {txt_j}, true);
                                    if (!el) return JSON.stringify({{ok:false, err:'not found'}});
                                    w.setInput(el, {val_j});
                                    return JSON.stringify({{ok:true, len: String(el.value || el.textContent || '').length}});
                                }})()"#,
                                sel_j = serde_json::to_string(sel).unwrap(),
                                txt_j = serde_json::to_string(txt).unwrap(),
                                val_j = serde_json::to_string(val).unwrap(),
                            );
                            sess.eval_with_helpers(&js, false).map(|v| v.as_str().unwrap_or("ok").to_string())
                        }
                        "wait_for" => {
                            let max_ms = stp.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(5000).clamp(100, 30_000);
                            let js = format!(
                                "globalThis.__wmcp.waitFor({sel_j}, {txt_j}, {max_ms}, true).then(r => JSON.stringify(r))",
                                sel_j = serde_json::to_string(sel).unwrap(),
                                txt_j = serde_json::to_string(txt).unwrap(),
                            );
                            match sess.eval_with_helpers(&js, true) {
                                Ok(Value::String(s)) => {
                                    let d: Value = serde_json::from_str(&s).unwrap_or(Value::Null);
                                    if d["ok"].as_bool().unwrap_or(false) {
                                        Ok("found".into())
                                    } else {
                                        Err(format!("wait_for timed out after {max_ms}ms"))
                                    }
                                }
                                Ok(_) => Err(format!("wait_for timed out after {max_ms}ms")),
                                Err(e) => Err(e),
                            }
                        }
                        "eval" => {
                            let js = stp.get("js").or_else(|| stp.get("script")).and_then(|v| v.as_str()).unwrap_or("null");
                            sess.eval_value(js, false).map(|v| match v { Value::String(s) => s, o => o.to_string() })
                        }
                        "read" => sess.eval_with_helpers("globalThis.__wmcp.readPage()", false).map(|v| v.as_str().unwrap_or("").to_string()),
                        other_a => Err(format!("unsupported burst action '{other_a}'")),
                    };
                    match step_res {
                        Ok(msg) => {
                            ok_n += 1;
                            let short: String = msg.chars().take(140).collect();
                            log_lines.push(format!("[{}] OK {act} ({}ms): {short}", i + 1, s0.elapsed().as_millis()));
                        }
                        Err(e) => {
                            log_lines.push(format!("[{}] ERR {act} ({}ms): {e}", i + 1, s0.elapsed().as_millis()));
                            break;
                        }
                    }
                }
                sess.close();
            }
            Ok(format!(
                "Browser burst complete: {ok_n}/{} steps in {}ms (single pooled CDP socket)\n{}",
                steps.len(),
                t0.elapsed().as_millis(),
                log_lines.join("\n")
            ))
        }

        "close_agent_tabs" => close_agent_tabs_on_port(port),

        "watch_network" => {
            let t = pick_tab(&tabs, tab_spec)?;
            let timeout_ms = a.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(5000).clamp(200, 30000);
            let idle_ms = a.get("idle_ms").and_then(|v| v.as_u64()).unwrap_or(400).clamp(100, 5000);
            let mut sess = WsCdp::connect(&t.ws, 5000)?;
            let t0 = Instant::now();
            let (total_seen, remaining, recent) = sess.watch_network_idle(timeout_ms, idle_ms)?;
            sess.close();
            let summary = json!({"total_seen": total_seen, "in_flight_remaining": remaining, "recent": recent});
            Ok(format!(
                "[watch_network | CDP Network.enable] settled in {}ms (idle>={}ms, seen={total_seen}, in_flight={remaining})
{}",
                t0.elapsed().as_millis(),
                idle_ms,
                summary
            ))
        }

        "ax_read" => {
            let t = pick_tab(&tabs, tab_spec)?;
            let max_nodes = a.get("max_nodes").and_then(|v| v.as_u64()).unwrap_or(250).clamp(20, 1000) as usize;
            let want_diff = a.get("diff").and_then(|v| v.as_bool()).unwrap_or(false);
            let mut sess = WsCdp::connect(&t.ws, 10000)?;
            let res = sess.call("Accessibility.getFullAXTree", json!({}))?;
            sess.close();
            let nodes = res["nodes"].as_array().map(|v| v.as_slice()).unwrap_or(&[]);
            let compact = compact_ax_nodes(nodes, max_nodes);
            let store = AX_SNAPSHOTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
            let mut map = store.lock().unwrap();
            if map.len() >= 64 && !map.contains_key(&t.id) {
                if let Some(k) = map.keys().next().cloned() { map.remove(&k); }
            }
            if want_diff {
                if let Some(prev) = map.insert(t.id.clone(), compact.clone()) {
                    let (delta, saved) = compute_dom_diff(&prev, &compact);
                    return Ok(format!(
                        "[ax_read diff | {} ({}) | full={}B -> delta={}B | saved={saved}%]
{delta}",
                        t.title, t.url, compact.len(), delta.len()
                    ));
                }
            } else {
                map.insert(t.id.clone(), compact.clone());
            }
            Ok(format!(
                "[ax_read | {} ({}) | raw_nodes={} -> {}B]
{compact}",
                t.title, t.url, nodes.len(), compact.len()
            ))
        }

        "click_node" => {
            let bid = a.get("backend_node_id").and_then(|v| v.as_i64()).ok_or("click_node requires integer 'backend_node_id' from ax_read")?;
            let t = pick_tab(&tabs, tab_spec)?;
            let mut sess = WsCdp::connect(&t.ws, 8000)?;
            let res = sess.call("DOM.resolveNode", json!({"backendNodeId": bid}))?;
            let oid = res["object"]["objectId"].as_str().ok_or("DOM.resolveNode did not return objectId")?;
            let _ = sess.call("Runtime.callFunctionOn", json!({
                "objectId": oid,
                "functionDeclaration": "function() { this.scrollIntoView && this.scrollIntoView({block:'center', inline:'center', behavior:'instant'}); this.focus && this.focus({preventScroll:true}); this.click(); return this.tagName || 'ok'; }",
                "returnByValue": true
            }))?;
            sess.close();
            Ok(format!("[click_node] clicked backendNodeId={bid} on {} [background via CDP]", t.title))
        }

        "scroll_load" => {
            let t = pick_tab(&tabs, tab_spec)?;
            let max_scrolls = a.get("max_scrolls").and_then(|v| v.as_u64()).unwrap_or(5).clamp(1, 30);
            let settle_ms = a.get("settle_ms").and_then(|v| v.as_u64()).unwrap_or(450).clamp(100, 3000);
            let sel = a.get("selector").and_then(|v| v.as_str()).unwrap_or("");
            let mut sess = WsCdp::connect(&t.ws, 15000)?;
            let js = format!(
                r#"(async () => {{
                    const el = {sel_j} ? document.querySelector({sel_j}) : (document.scrollingElement || document.documentElement);
                    if (!el) return JSON.stringify({{ok:false, err:'scroll container not found'}});
                    const startH = el.scrollHeight;
                    let prevH = startH, scrolls = 0;
                    for (let i = 0; i < {max_scrolls}; i++) {{
                        el.scrollTop = el.scrollHeight;
                        scrolls++;
                        await new Promise(r => setTimeout(r, {settle_ms}));
                        if (el.scrollHeight <= prevH) break;
                        prevH = el.scrollHeight;
                    }}
                    return JSON.stringify({{ok:true, scrolls, startHeight: startH, endHeight: el.scrollHeight, grewBy: el.scrollHeight - startH}});
                }})()"#,
                sel_j = serde_json::to_string(sel).unwrap(),
            );
            let v = sess.eval_value(&js, true)?;
            sess.close();
            Ok(format!("[scroll_load] {}", v.as_str().unwrap_or("{}")))
        }

        "smart_wait" => {
            let t = pick_tab(&tabs, tab_spec)?;
            let timeout_ms = a.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(6000).clamp(200, 30000);
            let quiet_ms = a.get("quiet_ms").and_then(|v| v.as_u64()).unwrap_or(350).clamp(50, 5000);
            let sel = a.get("selector").and_then(|v| v.as_str()).unwrap_or("");
            let text_wait = a.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let mut sess = WsCdp::connect(&t.ws, timeout_ms + 3000)?;
            let js = format!(
                r#"new Promise(resolve => {{
                    const t0 = performance.now();
                    const quietMs = {quiet_ms};
                    const sel = {sel_j};
                    const txt = {txt_j};
                    let done = false;
                    let obs = null;
                    let quietTimer = null;
                    let maxTimer = null;
                    const matchCond = () => {{
                        if (sel && !document.querySelector(sel)) return false;
                        if (txt && !(document.body && (document.body.innerText || '').includes(txt))) return false;
                        return document.readyState !== 'loading';
                    }};
                    const finish = (ok, reason) => {{
                        if (done) return;
                        done = true;
                        if (obs) try {{ obs.disconnect(); }} catch (_) {{}}
                        if (quietTimer) clearTimeout(quietTimer);
                        if (maxTimer) clearTimeout(maxTimer);
                        requestAnimationFrame(() => requestAnimationFrame(() => {{
                            resolve(JSON.stringify({{ok, reason, elapsed_ms: Math.round(performance.now() - t0), url: location.href, title: document.title}}));
                        }}));
                    }};
                    const scheduleQuiet = () => {{
                        if (quietTimer) clearTimeout(quietTimer);
                        quietTimer = setTimeout(() => {{
                            if (matchCond()) finish(true, 'settled');
                        }}, quietMs);
                    }};
                    const onReady = () => {{ if (matchCond()) scheduleQuiet(); }};
                    try {{
                        obs = new MutationObserver(() => {{ scheduleQuiet(); }});
                        obs.observe(document.documentElement || document, {{childList: true, subtree: true, attributes: true, characterData: true}});
                    }} catch (_) {{}}
                    if (document.readyState === 'loading') {{
                        document.addEventListener('DOMContentLoaded', onReady, {{once: true}});
                    }}
                    maxTimer = setTimeout(() => finish(matchCond(), 'timeout'), {timeout_ms});
                    scheduleQuiet();
                }})"#,
                sel_j = serde_json::to_string(sel).unwrap(),
                txt_j = serde_json::to_string(text_wait).unwrap(),
            );
            let v = sess.eval_value(&js, true)?;
            sess.close();
            Ok(format!("[smart_wait] {}", v.as_str().unwrap_or("{}")))
        }

        "extract_table" => {
            let t = pick_tab(&tabs, tab_spec)?;
            let max_rows = a.get("max_rows").and_then(|v| v.as_u64()).unwrap_or(50).clamp(1, 200);
            let sel = a.get("selector").and_then(|v| v.as_str()).unwrap_or("");
            let fmt = a.get("format").and_then(|v| v.as_str()).unwrap_or("json");
            let mut sess = WsCdp::connect(&t.ws, 10000)?;
            let js = format!(
                r#"(() => {{
                    const tbl = {sel_j} ? document.querySelector({sel_j}) : document.querySelector('table, [role="table"], [role="grid"]');
                    if (!tbl) return JSON.stringify({{ok:false, err:'no table or grid found'}});
                    const rows = Array.from(tbl.querySelectorAll('tr, [role="row"]')).slice(0, {max_rows} + 1);
                    if (!rows.length) return JSON.stringify({{ok:true, headers:[], rows:[]}});
                    const cellsOf = r => Array.from(r.querySelectorAll('th, td, [role="columnheader"], [role="gridcell"], [role="cell"]'))
                        .map(c => (c.innerText || c.textContent || '').trim().replace(/\s+/g, ' ').slice(0, 180));
                    const hdr = cellsOf(rows[0]);
                    const rawRows = [];
                    for (let i = 1; i < rows.length; i++) {{
                        const vals = cellsOf(rows[i]);
                        if (!vals.some(Boolean)) continue;
                        rawRows.push(vals);
                    }}
                    if ({fmt_j} === 'markdown' || {fmt_j} === 'md') {{
                        return [
                            '| ' + hdr.join(' | ') + ' |',
                            '| ' + hdr.map(() => '---').join(' | ') + ' |',
                            ...rawRows.map(r => '| ' + r.join(' | ') + ' |')
                        ].join('\n');
                    }}
                    const out = rawRows.map(vals => {{
                        const obj = {{}};
                        vals.forEach((v, idx) => {{ obj[hdr[idx] || ('col_' + idx)] = v; }});
                        return obj;
                    }});
                    return JSON.stringify({{ok:true, count: out.length, headers: hdr, rows: out}});
                }})()"#,
                sel_j = serde_json::to_string(sel).unwrap(),
                fmt_j = serde_json::to_string(fmt).unwrap(),
            );
            let v = sess.eval_value(&js, false)?;
            sess.close();
            Ok(format!("[extract_table]\n{}", v.as_str().unwrap_or("{}")))
        }

        "download_wait" => run_download_wait(a),

        "cookies_check" => {
            let t = pick_tab(&tabs, tab_spec)?;
            let domain = a.get("domain").and_then(|v| v.as_str());
            let mut sess = WsCdp::connect(&t.ws, 6000)?;
            let res = sess.call("Network.getCookies", json!({}))?;
            sess.close();
            let list = res["cookies"].as_array().map(|v| v.as_slice()).unwrap_or(&[]);
            let safe = redact_cookies_summary(list, domain);
            Ok(format!(
                "[cookies_check | values redacted | matched={}]
{}",
                safe.len(),
                serde_json::to_string(&safe).unwrap_or_else(|_| "[]".into())
            ))
        }

        "press_key" => {
            let key = a.get("key").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).ok_or("press_key requires 'key' (e.g. Escape, Tab, Enter, ArrowDown)")?;
            let modifiers = a.get("modifiers").and_then(|v| v.as_i64()).unwrap_or(0);
            let (code, vk) = match key {
                "Escape" => ("Escape", 27),
                "Tab" => ("Tab", 9),
                "Enter" => ("Enter", 13),
                "Backspace" => ("Backspace", 8),
                "ArrowDown" => ("ArrowDown", 40),
                "ArrowUp" => ("ArrowUp", 38),
                "ArrowLeft" => ("ArrowLeft", 37),
                "ArrowRight" => ("ArrowRight", 39),
                "Space" | " " => ("Space", 32),
                "Home" => ("Home", 36),
                "End" => ("End", 35),
                "PageDown" => ("PageDown", 34),
                "PageUp" => ("PageUp", 33),
                other => (other, 0),
            };
            let t = pick_tab(&tabs, tab_spec)?;
            let mut sess = WsCdp::connect(&t.ws, 5000)?;
            sess.call_pipeline(&[
                ("Input.dispatchKeyEvent", json!({"type": "rawKeyDown", "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": modifiers})),
                ("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": modifiers})),
            ])?;
            sess.close();
            Ok(format!("[press_key] dispatched {key} (modifiers={modifiers}) on {} [background via CDP]", t.title))
        }

        "dom_diff" => {
            let t = pick_tab(&tabs, tab_spec)?;
            let snap_key = a
                .get("key")
                .and_then(|v| v.as_str())
                .filter(|k| !k.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| t.id.clone());
            let mut sess = WsCdp::connect(&t.ws, 5000)?;
            let curr = sess
                .eval_value("(document.body && document.body.innerText) ? document.body.innerText : ''", false)?
                .as_str()
                .unwrap_or("")
                .to_string();
            sess.close();
            let store = DOM_SNAPSHOTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
            let mut map = store.lock().unwrap();
            if map.len() >= 64 && !map.contains_key(&snap_key) {
                if let Some(k) = map.keys().next().cloned() {
                    map.remove(&k);
                }
            }
            if let Some(prev) = map.insert(snap_key.clone(), curr.clone()) {
                let (delta, saved) = compute_dom_diff(&prev, &curr);
                Ok(format!(
                    "[dom_diff key={snap_key} | full={}B -> delta={}B | saved={saved}%]
{delta}",
                    curr.len(),
                    delta.len()
                ))
            } else {
                Ok(format!(
                    "[dom_diff key={snap_key}] Baseline snapshot saved ({} chars). Call Browser(action='dom_diff') after your action to get a change-only delta.",
                    curr.len()
                ))
            }
        }

        other => Err(format!(
            "Unknown Browser action '{other}'. Supported: tabs, open, navigate, close, read, smart_read, ax_read, click_node, form_inspect, form_fill, click, fill, select, check, upload, wait_for, eval, screenshot, proof_screenshot, detect_blockers, dismiss_blockers, configure_autonomy, watch_network, dom_diff, scroll_load, extract_table, download_wait, cookies_check, press_key, burst, multi_tab_extract, autofill_login, wait_for_human_gate, close_agent_tabs, launch_signed_in"
        )),
    }
}



fn run_download_wait(a: &Value) -> Result<String, String> {
    let dir_s = a.get("dir").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
    let dir = match dir_s {
        Some(d) => std::path::PathBuf::from(d),
        None => std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(|h| std::path::PathBuf::from(h).join("Downloads")).unwrap_or_else(std::env::temp_dir),
    };
    let timeout_ms = a.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(15000).clamp(500, 120000);
    let t0 = Instant::now();
    let started = std::time::SystemTime::now() - Duration::from_secs(5);
    loop {
        let mut active_tmp = false;
        let mut newest: Option<(std::time::SystemTime, std::path::PathBuf, u64)> = None;
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name.ends_with(".crdownload") || name.ends_with(".part") || name.ends_with(".download") {
                    active_tmp = true;
                    continue;
                }
                if let Ok(meta) = ent.metadata() {
                    if meta.is_file() {
                        if let Ok(mt) = meta.modified() {
                            if mt >= started && newest.as_ref().map(|n| mt > n.0).unwrap_or(true) {
                                newest = Some((mt, p, meta.len()));
                            }
                        }
                    }
                }
            }
        }
        if !active_tmp {
            if let Some((_, p, sz)) = newest {
                return Ok(format!(
                    "[download_wait] ready in {}ms: {} ({sz} bytes)",
                    t0.elapsed().as_millis(),
                    p.display()
                ));
            }
        }
        if t0.elapsed() >= Duration::from_millis(timeout_ms) {
            return Err(format!(
                "download_wait timed out after {timeout_ms}ms in {} (in_progress={active_tmp})",
                dir.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(80));
    }
}

pub(crate) fn is_wait_for_change_mode(selector: &str, text: &str) -> bool {
    let t = text.trim();
    if selector.trim().is_empty() && t.is_empty() {
        return true;
    }
    let tl = t.to_ascii_lowercase();
    matches!(tl.as_str(), "change" | "new_message" | "reply")
        || tl.starts_with("new:")
        || tl.starts_with("change:")
}

pub(crate) fn resolve_wait_for_timeout_ms(a: &Value, is_change: bool) -> u64 {
    let max_ms = if is_change { 120_000 } else { 120_000 };
    if let Some(ms) = a.get("timeout_ms").and_then(|v| v.as_u64()) {
        return ms.clamp(200, max_ms);
    }
    if let Some(sec) = a.get("timeout").and_then(|v| v.as_f64()) {
        if sec.is_finite() && sec > 0.0 {
            return ((sec * 1000.0).round() as u64).clamp(200, max_ms);
        }
    }
    if is_change { 60_000 } else { 10_000 }
}

pub(crate) fn build_wait_for_js(selector: &str, text: &str, timeout_ms: u64) -> (String, bool) {
    let is_change = is_wait_for_change_mode(selector, text);
    let sel_j = serde_json::to_string(selector).unwrap();
    if is_change {
        let t = text.trim();
        let tl = t.to_ascii_lowercase();
        let filter = if tl.starts_with("new:") {
            t[4..].trim()
        } else if tl.starts_with("change:") {
            t[7..].trim()
        } else {
            ""
        };
        let filter_j = serde_json::to_string(filter).unwrap();
        let js = format!(
            "globalThis.__wmcp.waitForChange({sel_j}, {filter_j}, {timeout_ms}, 250).then(r => JSON.stringify(r))"
        );
        (js, true)
    } else {
        let txt_j = serde_json::to_string(text).unwrap();
        let js = format!(
            "globalThis.__wmcp.waitFor({sel_j}, {txt_j}, {timeout_ms}, false).then(r => JSON.stringify(r))"
        );
        (js, false)
    }
}

fn is_local_devtools_ws(ws: &str) -> bool {
    let Ok(parsed) = url::Url::parse(ws) else {
        return false;
    };
    if parsed.scheme() != "ws" || !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    if parsed.port().is_none() {
        return false;
    }
    matches!(
        parsed.host_str(),
        Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
    )
}

/// Preserves scheme/host/path punctuation required by Chrome `/json/new?{url}` while
/// stripping CR/LF control characters and encoding whitespace so HTTP request framing stays safe.
fn sanitize_cdp_new_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if ch == '\r' || ch == '\n' {
            break;
        }
        if ch.is_control() {
            continue;
        }
        if ch == ' ' {
            out.push_str("%20");
        } else {
            out.push(ch);
        }
    }
    out
}

/// Ensures a newly created tab commits `target_url` (and triggers `Page.navigate` once if
/// custom-profile headless Chrome leaves the fresh target on `about:blank`), pre-warming
/// `globalThis.__wmcp` helpers on the pooled socket when committed and discarding the socket
/// cleanly if initial renderer startup timed out (never returning a desynchronized socket).
fn await_opened_tab_ready(port: u16, target_id: &str, target_url: &str) -> String {
    let want = target_url.trim();
    if want.is_empty() || want == "about:blank" || target_id.is_empty() {
        return want.to_string();
    }
    let tab_ws = format!("ws://127.0.0.1:{port}/devtools/page/{target_id}");
    let Ok(mut sess) = WsCdp::connect(&tab_ws, 1_500) else {
        return want.to_string();
    };
    let start = Instant::now();
    let deadline = start + Duration::from_millis(3_500);
    let mut nudged_nav = false;
    let mut committed = false;
    let mut cur_url = want.to_string();
    const OPEN_READY_JS: &str =
        "JSON.stringify({r:document.readyState||'',u:location.href||''})";
    let mut poll_ms = 15u64;
    while Instant::now() < deadline {
        match sess.eval_value(OPEN_READY_JS, false) {
            Ok(Value::String(s)) => {
                if let Ok(d) = serde_json::from_str::<Value>(&s) {
                    let u = d["u"].as_str().unwrap_or("");
                    let r = d["r"].as_str().unwrap_or("");
                    if !u.is_empty() && u != "about:blank" {
                        cur_url = u.to_string();
                        if r == "complete" || r == "interactive" {
                            committed = true;
                            break;
                        }
                    } else if !nudged_nav && start.elapsed() >= Duration::from_millis(350) {
                        let _ = sess.call("Page.navigate", json!({"url": want}));
                        sess.execution_context_id = None;
                        nudged_nav = true;
                    }
                }
            }
            Ok(_) => {}
            Err(_) => {
                // Socket timed out or reset while Chrome booted the first renderer: reconnect
                // cleanly if budget remains rather than returning a desynchronized socket.
                if Instant::now() + Duration::from_millis(300) >= deadline {
                    sess.poisoned = true;
                    break;
                }
                if sess.reconnect_once().is_err() {
                    sess.poisoned = true;
                    break;
                }
                sess.set_socket_timeout(1_500);
            }
        }
        std::thread::sleep(Duration::from_millis(poll_ms));
        poll_ms = (poll_ms + 15).min(60);
    }
    if committed {
        // Pre-warm helpers on the already-open committed socket so the immediate follow-up
        // burst/click/read starts at 0 setup RTTs.
        let _ = sess.ensure_helpers();
    } else {
        sess.poisoned = true;
    }
    sess.close();
    cur_url
}

fn find_devtools_browser_ws(port: u16) -> Option<String> {
    if let Some(ws) = candidate_ports(Some(port)).into_iter().find_map(|(p, _, _, ws_path)| {
        if p == port {
            ws_path.map(|wp| format!("ws://127.0.0.1:{port}{wp}"))
        } else {
            None
        }
    }) {
        return Some(ws);
    }
    // Custom --user-data-dir / headless Chrome instances do not write DevToolsActivePort
    // into the default system profile; query localhost /json/version instead.
    let (code, body) = http_req(port, "GET", "/json/version", 1500)?;
    if code != 200 {
        return None;
    }
    let v: Value = serde_json::from_str(&body).ok()?;
    let ws = v.get("webSocketDebuggerUrl").and_then(|u| u.as_str())?;
    is_local_devtools_ws(ws).then(|| ws.to_string())
}

pub fn list_tabs_on_port(port: u16) -> Result<Vec<TabInfo>, String> {
    discover_port_and_tabs(Some(port)).map(|(_, t)| t)
}

pub fn pick_tab_public<'a>(tabs: &'a [TabInfo], tab_spec: Option<&str>) -> Result<&'a TabInfo, String> {
    pick_tab(tabs, tab_spec)
}

#[cfg(test)]
mod browser_priority_tests {
    use super::*;

    /// A whole request. Closing a socket with part of it unread resets the
    /// connection, and the reply is lost with it.
    fn read_head(stream: &mut impl std::io::Read) -> String {
        let (mut head, mut buf) = (Vec::new(), [0u8; 512]);
        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut buf) {
                Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
                _ => break,
            }
        }
        String::from_utf8_lossy(&head).into_owned()
    }

    #[test]
    fn test_explicit_port_must_be_isolated() {
        assert!(candidate_ports(Some(9222)).is_empty());
        assert!(candidate_ports(Some(9244)).is_empty());
        assert_eq!(candidate_ports(Some(9223)).len(), 1);
        assert!(launch_signed_in_browser(9222).is_err());
    }

    #[test]
    fn test_agent_tab_hygiene_tracker() {
        track_agent_tab("tab-test-1");
        track_agent_tab("tab-test-1"); // dedupe
        track_agent_tab("tab-test-2");
        assert!(agent_opened_tabs_count() >= 2);
        let mut list = agent_tabs_lock();
        list.retain(|x| x != "tab-test-1" && x != "tab-test-2");
    }

    #[test]
    fn test_prefers_signed_in_chrome_over_headless() {
        let tabs = vec![TabInfo {
            id: "1".into(),
            title: "Gmail".into(),
            url: "https://mail.google.com".into(),
            ws: "ws://127.0.0.1:9222/devtools/page/1".into(),
        }];
        let signed_in = score_browser_candidate(true, "Chrome/158.0", &tabs);
        let headless = score_browser_candidate(false, "HeadlessChrome/158.0", &[]);
        assert!(signed_in > headless + 100);
    }

    #[test]
    fn test_fused_burst_js_covers_form_and_wait_for_single_rtt() {
        let steps = vec![
            json!({"action": "fill", "selector": "#email", "value": "ana@example.com"}),
            json!({"action": "select", "selector": "#country", "value": "US"}),
            json!({"action": "check", "selector": "#agree", "checked": true}),
            json!({"action": "click", "selector": "button[type=submit]"}),
            json!({"action": "wait_for", "text": "Application submitted", "timeout_ms": 4000}),
            json!({"action": "smart_read", "compact": true}),
        ];
        let (js, is_async, extra_ms) = build_fused_burst_js(&steps).expect("should fuse all 6 steps");
        assert!(is_async, "wait_for requires async fused IIFE");
        assert_eq!(extra_ms, 4000);
        assert!(js.starts_with("(async () => {"));
        assert!(js.contains("__w.setInput"));
        assert!(js.contains("__w.clickEl"));
        assert!(js.contains("await __w.waitFor"));
        assert!(js.contains("__w.smartRead(true)"));

        let sync_steps = vec![
            json!({"action": "fill", "selector": "[0]", "value": "hello"}),
            json!({"action": "click", "selector": "[1]"}),
        ];
        let (sync_js, sync_async, sync_wait) = build_fused_burst_js(&sync_steps).expect("sync fuse");
        assert!(!sync_async);
        assert_eq!(sync_wait, 0);
        assert!(sync_js.starts_with("(() => {"));

        assert!(build_fused_burst_js(&[]).is_none());
        assert!(build_fused_burst_js(&[json!({"action": "unknown_op"})]).is_none());
    }

    #[test]
    fn test_wmcp_helpers_js_fast_path_and_mutation_observer() {
        assert!(WMCP_HELPERS_JS.contains("idMap.get(m[1])"));
        assert!(WMCP_HELPERS_JS.contains("document.querySelector(trimmed)"));
        assert!(WMCP_HELPERS_JS.contains("new MutationObserver(probe)"));
        assert!(WMCP_HELPERS_JS.contains("waitForOption"));
        assert!(WMCP_HELPERS_JS.contains("labelFor = new Map()"));
        assert!(WMCP_HELPERS_JS.contains("v: 2"));
    }

    #[test]
    fn test_ws_cdp_execution_context_cache_lifecycle() {
        let mut ws = WsCdp {
            pool_key: "ws://test".into(),
            ws_url: "ws://test".into(),
            target_id: None,
            main_frame_id: None,
            timeout_ms: 5000,
            sock: None,
            next_id: 1,
            was_pooled: false,
            poisoned: false,
            enabled_domains: 0,
            session_id: Some("sess-1".into()),
            execution_context_id: None,
            tx_buf: Vec::with_capacity(256),
        };
        ws.observe_event(&json!({
            "sessionId": "sess-other",
            "method": "Runtime.executionContextCreated",
            "params": {"context": {"id": 99, "auxData": {"isDefault": true, "type": "default"}}}
        }));
        assert_eq!(ws.execution_context_id, None);

        ws.observe_event(&json!({
            "sessionId": "sess-1",
            "method": "Runtime.executionContextCreated",
            "params": {"context": {"id": 42, "auxData": {"isDefault": true, "type": "default"}}}
        }));
        assert_eq!(ws.execution_context_id, Some(42));
        let p = ws.eval_params("1+1", true, false);
        assert_eq!(p["contextId"], json!(42));

        ws.observe_event(&json!({
            "sessionId": "sess-1",
            "method": "Page.frameNavigated",
            "params": {"frame": {"id": "child", "parentId": "main"}}
        }));
        assert_eq!(ws.execution_context_id, Some(42));

        ws.observe_event(&json!({
            "sessionId": "sess-1",
            "method": "Page.frameNavigated",
            "params": {"frame": {"id": "main"}}
        }));
        assert_eq!(ws.execution_context_id, None);
        let p2 = ws.eval_params("1+1", true, false);
        assert!(p2.get("contextId").is_none());

        ws.execution_context_id = Some(77);
        ws.observe_event(&json!({
            "sessionId": "sess-1",
            "method": "Runtime.executionContextDestroyed",
            "params": {"executionContextId": 77}
        }));
        assert_eq!(ws.execution_context_id, None);
    }

    #[test]
    fn test_target_discovery_cache_hit_ttl_and_invalidation() {
        let mut cache = TargetDiscoveryCache::default();
        let t0 = Instant::now();
        let tabs_a = vec![TabInfo {
            id: "tab-a".into(),
            title: "Solutions".into(),
            url: "https://support.apple.com".into(),
            ws: "ws://127.0.0.1:9222/devtools/page/tab-a".into(),
        }];
        let tabs_b = vec![TabInfo {
            id: "tab-b".into(),
            title: "Docs".into(),
            url: "https://example.com".into(),
            ws: "ws://127.0.0.1:9223/devtools/page/tab-b".into(),
        }];

        cache.insert(None, 9222, tabs_a.clone(), t0);
        cache.insert(Some(9223), 9223, tabs_b.clone(), t0);

        // Hit within 2s TTL (auto query + explicit port query)
        let (p, got) = cache.get(None, t0 + Duration::from_millis(500), TARGET_CACHE_TTL).expect("warm auto hit");
        assert_eq!(p, 9222);
        assert_eq!(got[0].id, "tab-a");
        let (p2, got2) = cache.get(Some(9222), t0 + Duration::from_millis(500), TARGET_CACHE_TTL).expect("warm port hit");
        assert_eq!(p2, 9222);
        assert_eq!(got2[0].id, "tab-a");

        // Expiry at/after 2s TTL
        assert!(cache.get(None, t0 + TARGET_CACHE_TTL, TARGET_CACHE_TTL).is_none());
        assert!(cache.get(Some(9222), t0 + Duration::from_secs(3), TARGET_CACHE_TTL).is_none());

        // Per-port invalidation evicts only port 9222, leaving 9223 warm
        cache.invalidate_port(9222);
        assert!(cache.get(None, t0 + Duration::from_millis(100), TARGET_CACHE_TTL).is_none());
        assert!(cache.get(Some(9222), t0 + Duration::from_millis(100), TARGET_CACHE_TTL).is_none());
        assert!(cache.get(Some(9223), t0 + Duration::from_millis(100), TARGET_CACHE_TTL).is_some());

        // Full invalidation clears everything
        cache.invalidate_all();
        assert!(cache.get(Some(9223), t0 + Duration::from_millis(100), TARGET_CACHE_TTL).is_none());
    }

    #[test]
    fn test_wait_for_change_reply_mode_js_and_timeout() {
        // Explicit change/reply keywords trigger change mode
        let (js1, ch1) = build_wait_for_js("#chat-log", "reply", 60_000);
        assert!(ch1);
        assert!(js1.contains(r##"waitForChange("#chat-log", "", 60000, 250)"##));

        let (js2, ch2) = build_wait_for_js("", "new:Express Replacement", 90_000);
        assert!(ch2);
        assert!(js2.contains(r#"waitForChange("", "Express Replacement", 90000, 250)"#));

        let (js3, ch3) = build_wait_for_js("", "", 60_000);
        assert!(ch3);
        assert!(js3.contains(r#"waitForChange("", "", 60000, 250)"#));

        // Selector-only stays in standard presence mode (backwards-compatible)
        let (js4, ch4) = build_wait_for_js("#submit-btn", "", 10_000);
        assert!(!ch4);
        assert!(js4.contains(r##"waitFor("#submit-btn", "", 10000, false)"##));

        // Timeout resolution supports up to 120s via `timeout` (seconds) or `timeout_ms`
        assert_eq!(resolve_wait_for_timeout_ms(&json!({"timeout": 90}), true), 90_000);
        assert_eq!(resolve_wait_for_timeout_ms(&json!({"timeout": 180}), true), 120_000);
        assert_eq!(resolve_wait_for_timeout_ms(&json!({}), true), 60_000);
        assert_eq!(resolve_wait_for_timeout_ms(&json!({}), false), 10_000);
        assert_eq!(resolve_wait_for_timeout_ms(&json!({"timeout_ms": 45000}), true), 45_000);
    }

    #[test]
    fn test_compact_digest_and_full_dom_click_helpers() {
        assert!(WMCP_HELPERS_JS.contains("function compactDigest(maxItems, maxChars)"));
        assert!(WMCP_HELPERS_JS.contains("function waitForChange(sel, filterText, timeoutMs, debounceMs)"));
        assert!(WMCP_HELPERS_JS.contains("el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' })"));
        assert!(WMCP_HELPERS_JS.contains("el.textContent"));
        assert!(WMCP_HELPERS_JS.contains(r#"[tabindex]:not([tabindex="-1"])"#));
    }

    #[test]
    fn test_cdp_baremetal_20_action_loopback_floor() {
        use std::net::TcpListener;
        // 1. Measure pre-sized encoder vs baseline json!().to_string() over 1000 frames
        let sample_expr = "globalThis.__wmcp.clickEl(globalThis.__wmcp.find('#btn','Get more help',false))";
        let t_old = Instant::now();
        let mut old_bytes = 0usize;
        for id in 1..=1000i64 {
            let p = json!({"expression": sample_expr, "returnByValue": true, "awaitPromise": false, "contextId": 42});
            let req = json!({"id": id, "method": "Runtime.evaluate", "params": p, "sessionId": "S-1"});
            old_bytes += req.to_string().len();
        }
        let old_us = t_old.elapsed().as_micros();

        let t_new = Instant::now();
        let mut buf = Vec::with_capacity(512);
        let mut new_bytes = 0usize;
        for id in 1..=1000i64 {
            crate::cdp_pool::encode_runtime_evaluate(id, sample_expr, true, false, Some(42), Some("S-1"), false, &mut buf).unwrap();
            new_bytes += buf.len();
        }
        let new_us = t_new.elapsed().as_micros();
        assert_eq!(old_bytes, new_bytes);

        // 2. Measure 20-action WsCdp round-trip over local loopback WebSocket with TCP_NODELAY
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let _ = stream.set_nodelay(true);
            let mut ws = tungstenite::accept(stream).unwrap();
            while let Ok(msg) = ws.read() {
                if let Ok(txt) = msg.to_text() {
                    if let Ok(v) = serde_json::from_str::<Value>(txt) {
                        let id = v["id"].as_i64().unwrap_or(0);
                        let resp = format!("{{\"id\":{id},\"result\":{{\"result\":{{\"value\":\"ok\"}}}}}}");
                        if ws.send(tungstenite::Message::text(resp)).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        let ws_url = format!("ws://127.0.0.1:{port}/devtools/page/bench");
        let mut sess = WsCdp::connect(&ws_url, 2000).unwrap();
        assert!(sess.sock.as_ref().unwrap().get_ref().nodelay().unwrap());
        let t_20 = Instant::now();
        for _ in 0..20 {
            let v = sess.eval_value("1+1", false).unwrap();
            assert_eq!(v, Value::String("ok".into()));
        }
        let rtt20_us = t_20.elapsed().as_micros();
        sess.poisoned = true;
        sess.close();
        let _ = srv.join();
        eprintln!(
            "[cdp_bench] 1000x encode: old={old_us}us -> new={new_us}us | 20x loopback WsCdp RTT (TCP_NODELAY): {rtt20_us}us ({:.2}ms)",
            rtt20_us as f64 / 1000.0
        );
    }

    #[test]
    fn test_404_devtools_active_port_never_ws_probed() {
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let ws_path = "/devtools/browser/test-chrome-158-guid";
        let http_hits = Arc::new(AtomicUsize::new(0));
        let extra_accepts = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let http_hits_c = Arc::clone(&http_hits);
        let extra_accepts_c = Arc::clone(&extra_accepts);
        let done_c = Arc::clone(&done);

        let srv = std::thread::spawn(move || {
            while !done_c.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                        let req = read_head(&mut stream);
                        if req.starts_with("GET /json/list") {
                            http_hits_c.fetch_add(1, Ordering::SeqCst);
                            let _ = stream.write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                        } else {
                            // Any WebSocket upgrade or second probe counts as a forbidden WS accept!
                            extra_accepts_c.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let candidates = vec![(port, true, "Chrome", Some(ws_path.to_string()))];
        let err = discover_from_candidates(candidates, None, 500).unwrap_err();
        std::thread::sleep(Duration::from_millis(40));
        done.store(true, Ordering::SeqCst);
        let _ = srv.join();

        assert_eq!(http_hits.load(Ordering::SeqCst), 1, "expected exactly 1 /json/list HTTP probe");
        assert_eq!(
            extra_accepts.load(Ordering::SeqCst),
            0,
            "404 DevToolsActivePort must NEVER be WebSocket-probed automatically"
        );
        assert!(err.contains("HTTP 404"), "got: {err}");
        assert!(err.contains("launch_signed_in"), "got: {err}");
    }

    #[test]
    fn test_404_default_profile_skips_to_200_auto_profile_without_ws_probe() {
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;

        // Server 1: default Chrome profile returning 404 on /json/list
        let l404 = TcpListener::bind("127.0.0.1:0").unwrap();
        l404.set_nonblocking(true).unwrap();
        let port_404 = l404.local_addr().unwrap().port();
        let ws_accepts_404 = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let ws_accepts_404_c = Arc::clone(&ws_accepts_404);
        let done_c1 = Arc::clone(&done);
        let srv_404 = std::thread::spawn(move || {
            while !done_c1.load(Ordering::SeqCst) {
                match l404.accept() {
                    Ok((mut s, _)) => {
                        let _ = s.set_nonblocking(false);
                        let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
                        let req = read_head(&mut s);
                        if req.starts_with("GET /json/list") {
                            let _ = s.write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                        } else {
                            ws_accepts_404_c.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        // Server 2: ~/.mac-mcp/chrome-profile (port 9223 equivalent) returning 200 OK on /json/list
        let l200 = TcpListener::bind("127.0.0.1:0").unwrap();
        l200.set_nonblocking(true).unwrap();
        let port_200 = l200.local_addr().unwrap().port();
        let done_c2 = Arc::clone(&done);
        let srv_200 = std::thread::spawn(move || {
            let body = format!(
                r#"[{{"id":"TAB-9223","type":"page","title":"Auto Profile Tab","url":"https://example.com","webSocketDebuggerUrl":"ws://127.0.0.1:{port_200}/devtools/page/TAB-9223"}}]"#
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            while !done_c2.load(Ordering::SeqCst) {
                match l200.accept() {
                    Ok((mut s, _)) => {
                        let _ = s.set_nonblocking(false);
                        let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
                        read_head(&mut s);
                        let _ = s.write_all(resp.as_bytes());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        // Put the 404 default profile FIRST to prove we skip it with 0 WS probes and attach cleanly to 200 OK
        let candidates = vec![
            (port_404, true, "Chrome", Some("/devtools/browser/default-profile".to_string())),
            (port_200, true, "Chrome (auto-profile)", Some("/devtools/browser/auto-profile".to_string())),
        ];
        // Generous: this is about which server is asked, not how fast.
        let (found_port, tabs) = discover_from_candidates(candidates, None, 5000)
            .expect("should attach cleanly to 200 OK auto-profile");
        done.store(true, Ordering::SeqCst);
        let _ = srv_404.join();
        let _ = srv_200.join();

        assert_eq!(ws_accepts_404.load(Ordering::SeqCst), 0, "0 WS probes on 404 server");
        assert_eq!(found_port, port_200);
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].id, "TAB-9223");
    }

    #[test]
    fn test_extract_main_frame_id_from_page_ws_and_target() {
        assert_eq!(
            extract_main_frame_id("ws://127.0.0.1:9233/devtools/page/E730E8F2B8CAD9CC", None),
            Some("E730E8F2B8CAD9CC".to_string())
        );
        assert_eq!(
            extract_main_frame_id("ws://127.0.0.1:9222/devtools/browser/abc", Some("TARGET_123")),
            Some("TARGET_123".to_string())
        );
        assert_eq!(
            extract_main_frame_id("ws://127.0.0.1:9222/devtools/browser/abc", None),
            None
        );
    }

    #[test]
    fn test_ws_cdp_ignores_iframe_execution_context_hijack() {
        let mut ws = WsCdp {
            pool_key: "ws://127.0.0.1:9233/devtools/page/MAIN_FRAME_1".into(),
            ws_url: "ws://127.0.0.1:9233/devtools/page/MAIN_FRAME_1".into(),
            target_id: None,
            main_frame_id: Some("MAIN_FRAME_1".into()),
            timeout_ms: 5000,
            sock: None,
            next_id: 1,
            was_pooled: false,
            poisoned: false,
            enabled_domains: 0,
            session_id: None,
            execution_context_id: None,
            tx_buf: Vec::with_capacity(256),
        };
        ws.observe_event(&json!({
            "method": "Runtime.executionContextCreated",
            "params": {"context": {"id": 10, "auxData": {"isDefault": true, "type": "default", "frameId": "MAIN_FRAME_1"}}}
        }));
        assert_eq!(ws.execution_context_id, Some(10));

        // Same-origin iframe loads and fires default executionContextCreated -> MUST be ignored!
        ws.observe_event(&json!({
            "method": "Runtime.executionContextCreated",
            "params": {"context": {"id": 11, "auxData": {"isDefault": true, "type": "default", "frameId": "IFRAME_CHILD_99"}}}
        }));
        assert_eq!(ws.execution_context_id, Some(10));

        // Main frame navigates -> resets context and accepts new main frame context.
        ws.observe_event(&json!({
            "method": "Page.frameNavigated",
            "params": {"frame": {"id": "MAIN_FRAME_1"}}
        }));
        assert_eq!(ws.execution_context_id, None);
        ws.observe_event(&json!({
            "method": "Runtime.executionContextCreated",
            "params": {"context": {"id": 12, "auxData": {"isDefault": true, "type": "default", "frameId": "MAIN_FRAME_1"}}}
        }));
        assert_eq!(ws.execution_context_id, Some(12));
    }

    #[test]
    fn test_fused_burst_wait_for_reply_uses_wait_for_change_and_not_found_is_err() {
        let steps = vec![
            json!({"action": "fill", "selector": "#react-composer", "value": "hello"}),
            json!({"action": "click", "selector": "#react-send"}),
            json!({"action": "wait_for", "selector": "#chat-log", "text": "reply", "timeout_ms": 15000}),
        ];
        let (js, is_async, extra_ms) = build_fused_burst_js(&steps).expect("fused burst");
        assert!(is_async);
        assert_eq!(extra_ms, 15000);
        assert!(js.contains("waitForChange"), "reply mode must emit waitForChange");
        assert!(js.contains("[new_text]"), "reply mode must return [new_text]");
        assert!(
            js.contains("act:'fill', ok:false") && js.contains("act:'click', ok:false"),
            "missing fill/click target must emit ok:false"
        );
    }

    #[test]
    fn test_dedicated_automation_profile_dir_and_candidate_ports() {
        let dir = dedicated_automation_profile_dir();
        assert!(dir.is_some());
        let p = dir.unwrap();
        let s = p.to_string_lossy();
        assert!(s.contains("chrome-profile") || s.contains("WindowsMCP-Chrome"));
        let cands = candidate_ports(None);
        assert!(cands.iter().any(|(port, _, _, _)| *port == 9223));
        #[cfg(target_os = "macos")]
        {
            assert!(
                !cands.iter().any(|(port, _, _, _)| *port == 9222),
                "macOS default candidate_ports must NEVER enumerate port 9222: {cands:?}"
            );
            assert!(
                !cands.iter().any(|(_, _, label, _)| *label == "Chrome" || *label == "default:9222"),
                "macOS default candidate_ports must NEVER enumerate ~/Library/Application Support/Google/Chrome: {cands:?}"
            );
        }
        assert_eq!(cands.len(), 1);
    }
}

#[cfg(test)]
mod privacy_tests {
    use super::check_tab_privacy;

    #[test]
    fn test_browser_privacy_guard_blocks_incognito_and_web_vaults() {
        let vault_host = format!("{}{}", "vault.bitwarden", ".com");
        let err = check_tab_privacy(&vault_host, "Bitwarden Web Vault", "read").unwrap_err();
        assert!(err.contains("[PRIVACY REDACTED]"));
        assert!(err.contains("Browser(read)"));

        let err2 = check_tab_privacy("about:blank", "Google Chrome (Incognito)", "screenshot").unwrap_err();
        assert!(err2.contains("[PRIVACY REDACTED]"));
        assert!(err2.contains("Browser(screenshot)"));

        assert!(check_tab_privacy("about:blank", "Normal Docs", "read").is_ok());
    }

    #[test]
    fn test_w15_browser_preflight_blocks_opaque_delete_selector() {
        // Syntactically opaque selector `#btn-42` bypasses pure selector match...
        assert_eq!(
            crate::safety_gate::classify_browser_action("click", "#btn-42", None),
            None
        );
        // ...but DOM pre-flight resolution of innerText="Delete Repository" triggers SafetyGate!
        let hit = super::classify_dom_preflight_meta(
            "click",
            "#btn-42",
            "Delete Repository",
            "",
            "",
            "button",
            "",
        );
        assert!(hit.is_some(), "opaque selector with Delete innerText must trigger SafetyGate");
        let (reason, preview) = hit.unwrap();
        assert_eq!(reason, "destructive:delete");
        assert_eq!(preview, "Delete Repository");

        // Also catches input[type=submit] and aria-label="Pay Now"
        let hit2 = super::classify_dom_preflight_meta("click", "#x", "", "Pay Now", "", "button", "");
        assert_eq!(hit2.map(|(r, _)| r), Some("financial:pay_now"));
        let hit3 = super::classify_dom_preflight_meta("click", "#go", "", "", "Continue", "submit", "");
        assert_eq!(hit3.map(|(r, _)| r), Some("browser:submit"));
        // Benign button passes
        assert!(super::classify_dom_preflight_meta("click", "#next", "Next Page", "", "", "button", "").is_none());
    }

    #[test]
    fn test_w17_cdp_preflight_fail_closed_and_warm_pool_latency() {
        // 1. Fail-closed on timeout / CDP error
        let fail_closed = super::evaluate_preflight_outcome(
            "click",
            "#opaque-btn-42",
            Err("preflight timed out after 25ms".to_string()),
        );
        assert_eq!(
            fail_closed,
            Some(("browser:preflight_unverified", "#opaque-btn-42".to_string()))
        );
        // 2. Fail-closed on click_node without label
        let fail_node = super::evaluate_preflight_outcome(
            "click_node",
            "backend_node_id=99",
            Err("connection refused".to_string()),
        );
        assert_eq!(
            fail_node,
            Some(("browser:preflight_unverified", "backend_node_id=99".to_string()))
        );

        // 3. Mock local WS CDP server proving warm pooled Runtime.evaluate completes in < 5ms
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut ws = tungstenite::accept(stream).unwrap();
            for _ in 0..3 {
                let Ok(msg) = ws.read() else { break };
                if let tungstenite::Message::Text(txt) = msg {
                    let req: serde_json::Value = serde_json::from_str(&txt).unwrap_or_default();
                    let id = req.get("id").and_then(|v| v.as_u64()).unwrap_or(1);
                    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
                    let reply = if method == "DOM.resolveNode" {
                        serde_json::json!({
                            "id": id,
                            "result": { "object": { "objectId": "obj-1" } }
                        })
                    } else {
                        serde_json::json!({
                            "id": id,
                            "result": {
                                "result": {
                                    "type": "string",
                                    "value": "{\"innerText\":\"Delete Account\",\"ariaLabel\":\"\",\"value\":\"\",\"type\":\"button\",\"formAction\":\"\"}"
                                }
                            }
                        })
                    };
                    let _ = ws.send(tungstenite::Message::Text(reply.to_string().into()));
                }
            }
        });

        let ws_url = format!("ws://{addr}/devtools/page/mock1");
        let mut pool = super::CdpPreflightPool::new();
        let sess = super::WsCdp::connect(&ws_url, 1000).unwrap();
        let key = (addr.port(), ws_url.clone());
        pool.put(key.clone(), sess);

        // Warm hit: take from pool, eval_preflight_on_session, return to pool
        let t0 = std::time::Instant::now();
        let mut warm_sess = pool.take(&key).expect("warm session present");
        let meta = super::eval_preflight_on_session(&mut warm_sess, "#btn-42").unwrap();
        let warm_ms = t0.elapsed().as_millis();
        assert!(u128::from(warm_ms) < crate::util::time_limit(50), "warm pooled preflight should be fast, took {warm_ms}ms");
        let outcome = super::evaluate_preflight_outcome("click", "#btn-42", Ok(meta));
        assert_eq!(outcome, Some(("destructive:delete", "Delete Account".to_string())));

        // Also test click_node resolution on the same warm session
        let node_meta = super::eval_node_preflight_on_session(&mut warm_sess, 42).unwrap();
        let node_outcome = super::evaluate_preflight_outcome("click_node", "backend_node_id=42", Ok(node_meta));
        assert_eq!(node_outcome, Some(("destructive:delete", "Delete Account".to_string())));
        warm_sess.close();
        let _ = server.join();
    }
}

#[cfg(test)]
mod w19_browser_safety_tests {
    use super::*;

    #[test]
    fn test_w19_preflight_none_fails_closed_and_invalidate_clears_cached_target() {
        let none_outcome = evaluate_preflight_outcome("click", "#shadow-btn", Ok(None));
        assert_eq!(
            none_outcome.map(|(r, _)| r),
            Some("browser:preflight_unverified"),
            "Ok(None) on DOM preflight must fail closed instead of failing open"
        );

        {
            let mut g = cdp_preflight_pool().lock().unwrap_or_else(|e| e.into_inner());
            g.remember_target(Some(9223), None, 9223, "ws://127.0.0.1:9223/devtools/page/abc".into());
            assert!(g.cached_target(Some(9223), &None).is_some());
        }
        invalidate_discovery_cache();
        {
            let g = cdp_preflight_pool().lock().unwrap_or_else(|e| e.into_inner());
            assert!(
                g.cached_target(Some(9223), &None).is_none(),
                "invalidate_discovery_cache() must clear CdpPreflightPool::last_tab"
            );
        }
    }


    #[test]
    fn test_w28_01_cdp_preflight_hostname_outbound_comms() {
        let tld = ".com";
        let x_host = format!("x{tld}");
        let gm_host = format!("mail.google{tld}");
        let db_host = format!("dropbox{tld}");

        let r = classify_dom_preflight_meta_with_host(
            "click",
            "div[role='button']",
            "Post",
            "",
            "",
            "",
            "",
            &x_host,
        );
        assert_eq!(r.map(|x| x.0), Some("outbound_comms:browser_send"));

        let r2 = classify_dom_preflight_meta_with_host(
            "click",
            "div[role='button']",
            "Reply",
            "",
            "",
            "",
            "",
            &gm_host,
        );
        assert_eq!(r2.map(|x| x.0), Some("outbound_comms:browser_send"));

        let safe = classify_dom_preflight_meta_with_host(
            "click",
            "a.nav",
            "Inbox",
            "",
            "",
            "",
            "",
            &gm_host,
        );
        assert_eq!(safe, None);

        let safe_dropbox = classify_dom_preflight_meta_with_host(
            "click",
            "button.dl",
            "Download",
            "",
            "",
            "",
            "",
            &db_host,
        );
        assert_eq!(safe_dropbox, None);
    }

    #[test]
    fn af19_auto_launch_guard_and_clock_masked_dom_delta() {
        let mut g = CdpAutoLaunchGuard::new(15_000);
        let err = NO_CDP_HELP;
        assert!(!g.should_auto_launch("open", err, false, 1_000));
        assert!(!g.should_auto_launch("click", err, true, 1_000));
        assert!(g.should_auto_launch("open", err, true, 1_000));
        assert!(!g.should_auto_launch("open", err, true, 5_000));
        assert!(g.should_auto_launch("navigate", err, true, 17_000));

        let mut cache = PerTabDomCache::default();
        let page1 = "\
Navbar: Home | Orders | Billing | Settings | Help
Sidebar: Dashboard | Analytics | Team | Audit Log | API Keys | Integrations
Header: Ticket #4091 | Updated 12s ago | Clock 14:21:03
Price: $12.50 | Quantity: 15 | Status: Draft
Footer: Terms | Privacy | Status | Docs | Copyright 2026";
        let r1 = cache.diff_and_update("tab-1", page1);
        assert!(!r1.is_delta);

        let page2 = page1.replace("12s ago", "19s ago").replace("14:21:03", "14:21:10");
        let r2 = cache.diff_and_update("tab-1", &page2);
        assert!(r2.is_delta);
        assert_eq!(r2.changed_lines, 0);
        assert_eq!(r2.output, "(no visible DOM text changes)");
        assert!(r2.saved_pct >= 85);

        let page3 = page2.replace("$12.50", "$18.75").replace("Draft", "Submitted");
        let r3 = cache.diff_and_update("tab-1", &page3);
        assert_eq!(r3.changed_lines, 2);
        assert!(r3.output.contains("+ Price: $18.75 | Quantity: 15 | Status: Submitted"));
        assert!(r3.output.contains("- Price: $12.50 | Quantity: 15 | Status: Draft"));
        assert!(r3.saved_pct >= 60);

        // Aspect ratios like 16:9 MUST NOT mask to <TIME>, while 2:05 and 14:21:05 do.
        assert_eq!(
            normalize_volatile_time_key("Aspect 16:9 at 2:05 and 14:21:05"),
            "Aspect 16:9 at <TIME> and <TIME>"
        );
    }

    #[test]
    fn af32_tab_guard_and_form_fill_integrity_mask_secrets_and_catch_truncation() {
        let tab = TabInfo {
            id: "tab-42".into(),
            title: "Settings".into(),
            url: "https://example.com:443/settings/profile".into(),
            ws: "ws://127.0.0.1:9223/devtools/page/42".into(),
        };
        assert!(verify_optional_tab_guard(&json!({}), &tab).is_ok());
        assert!(verify_optional_tab_guard(
            &json!({"expected_tab_id": "tab-42", "expected_url": "HTTPS://example.com/other"}),
            &tab
        )
        .is_ok());
        let err_origin = verify_optional_tab_guard(
            &json!({"expected_url": "https://other.example.com/settings"}),
            &tab,
        )
        .unwrap_err();
        assert!(err_origin.contains("cross_origin_redirect_blocked"), "{err_origin}");
        let err_tab = verify_optional_tab_guard(&json!({"expected_tab_id": "tab-99"}), &tab)
            .unwrap_err();
        assert!(err_tab.contains("tab_id_mismatch"), "{err_tab}");

        // OK password readback MUST be masked as "<masked>"
        let ok_fields = json!({"password": "MySecretPassword!1", "name": "Alex"})
            .as_object()
            .unwrap()
            .clone();
        let ok_report = json!({
            "okCount": 2,
            "failCount": 0,
            "report": [
                {"key": "password", "ok": true, "kind": "text", "type": "password", "required": true, "readback": "MySecretPassword!1"},
                {"key": "name", "ok": true, "kind": "text", "type": "text", "required": true, "readback": "Alex"}
            ],
            "missingRequired": []
        });
        let ok_msg = format_and_verify_form_fill_result(&ok_fields, &ok_report, false).unwrap();
        assert!(!ok_msg.contains("MySecretPassword!1"), "{ok_msg}");
        assert!(ok_msg.contains("<masked>"), "{ok_msg}");

        // Truncated sensitive field + page-cleared normal field fail closed with masked diagnostics
        let bad_fields = json!({"api_key": "SuperSecretToken99", "notes": "Quarterly"})
            .as_object()
            .unwrap()
            .clone();
        let bad_report = json!({
            "okCount": 1,
            "failCount": 1,
            "report": [
                {"key": "api_key", "ok": false, "kind": "text", "type": "text", "required": true, "readback": "SuperSecret", "reason": "readback mismatch"},
                {"key": "notes", "ok": true, "kind": "text", "type": "text", "required": false, "readback": ""}
            ],
            "missingRequired": []
        });
        let bad_msg = format_and_verify_form_fill_result(&bad_fields, &bad_report, false).unwrap_err();
        assert!(bad_msg.contains("value_truncated"), "{bad_msg}");
        assert!(bad_msg.contains("value_cleared_by_page"), "{bad_msg}");
        assert!(!bad_msg.contains("SuperSecret"), "{bad_msg}");
        assert!(bad_msg.contains("<masked>"), "{bad_msg}");
    }

    #[test]
    fn test_v090_find_devtools_browser_ws_json_version_fallback_and_url_sanitize() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        fn read_req_head(stream: &mut impl Read) -> String {
            let (mut head, mut buf) = (Vec::new(), [0u8; 512]);
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buf) {
                    Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
                    _ => break,
                }
            }
            String::from_utf8_lossy(&head).into_owned()
        }

        // 1) Mock custom-profile headless Chrome serving /json/version on an ephemeral port
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let expected_ws = format!("ws://127.0.0.1:{port}/devtools/browser/custom-profile-42");
        let expected_ws_srv = expected_ws.clone();
        let srv = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let req = read_req_head(&mut stream);
                assert!(req.starts_with("GET /json/version HTTP/1.1"), "{req}");
                let body = format!(r#"{{"webSocketDebuggerUrl":"{expected_ws_srv}"}}"#);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        assert_eq!(find_devtools_browser_ws(port), Some(expected_ws));
        srv.join().unwrap();

        // 2) SSRF guard: reject non-localhost webSocketDebuggerUrl from /json/version
        let bad_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let bad_port = bad_listener.local_addr().unwrap().port();
        let bad_srv = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = bad_listener.accept() {
                let _ = read_req_head(&mut stream);
                let body = r#"{"webSocketDebuggerUrl":"ws://169.254.169.254:9222/devtools/browser/bad"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        assert_eq!(find_devtools_browser_ws(bad_port), None);
        bad_srv.join().unwrap();

        // 3) url::Url::parse belt-and-suspenders SSRF bypass checks
        assert!(is_local_devtools_ws("ws://127.0.0.1:9223/devtools/browser/ok"));
        assert!(is_local_devtools_ws("ws://localhost:9223/devtools/browser/ok"));
        assert!(is_local_devtools_ws("ws://[::1]:9223/devtools/browser/ok"));
        assert!(!is_local_devtools_ws("ws://127.0.0.1@evil.example:9223/devtools/browser/bad"));
        assert!(!is_local_devtools_ws("ws://127.0.0.1.evil.example:9223/devtools/browser/bad"));
        assert!(!is_local_devtools_ws("wss://127.0.0.1:9223/devtools/browser/bad"));
        assert!(!is_local_devtools_ws("ws://127.0.0.1/devtools/browser/noport"));

        // 4) /json/new fallback URL sanitization keeps scheme/host intact and strips CRLF injection
        assert_eq!(
            sanitize_cdp_new_url("http://127.0.0.1:8197/form?a=1&b=two words\r\nX-Injected: 1"),
            "http://127.0.0.1:8197/form?a=1&b=two%20words"
        );
    }

    #[test]
    fn test_v094_cdp_is_stale_error_excludes_read_timeouts() {
        assert!(!WsCdp::is_stale_error(
            "cdp read pipeline: Resource temporarily unavailable (os error 35)"
        ));
        assert!(!WsCdp::is_stale_error("cdp pipeline timed out"));
        assert!(!WsCdp::is_stale_error("cdp read Runtime.evaluate: WouldBlock"));
        assert!(WsCdp::is_stale_error("cdp read pipeline: Connection reset by peer"));
        assert!(WsCdp::is_stale_error("cdp send Runtime.evaluate: Broken pipe"));
        assert!(WsCdp::is_stale_error("Target closed"));
        assert!(WsCdp::is_stale_error("Session with given id not found"));
    }

}
