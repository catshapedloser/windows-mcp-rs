//! Optional fast path: if a local Chrome/Edge DevTools Protocol port is open, read the page DOM
//! directly (one Runtime.evaluate) instead of walking UIA, and drive background clicks/typing/scrolls
//! on web pages via CDP without taking focus or moving the real mouse/keyboard.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
#[cfg(windows)]
use windows::Win32::Foundation::RECT;

/// Stand-in so the shared CDP code compiles on macOS (only the Windows background-input paths use it).
#[cfg(not(windows))]
#[derive(Clone, Copy, Debug, Default)]
pub struct RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

pub struct CdpEl {
    pub kind: String,
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub action: Option<&'static str>,
}

pub struct CdpPage {
    pub url: String,
    pub inner_w: f64,
    pub els: Vec<CdpEl>,
}

const TARGETS_CACHE_TTL: Duration = Duration::from_secs(2);

static PORTS_CACHE: OnceLock<std::sync::Mutex<Option<(Instant, Vec<(u16, Option<String>)>)>>> = OnceLock::new();
static TARGETS_CACHE: OnceLock<RwLock<HashMap<u16, (Instant, Vec<Value>)>>> = OnceLock::new();

fn targets_cache() -> &'static RwLock<HashMap<u16, (Instant, Vec<Value>)>> {
    TARGETS_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

pub(crate) fn invalidate_targets_cache(port: Option<u16>) {
    if let Ok(mut w) = targets_cache().write() {
        if let Some(p) = port {
            w.remove(&p);
        } else {
            w.clear();
        }
    }
}

fn list_targets_cached_at(port: u16, now: Instant, ttl: Duration) -> Option<Vec<Value>> {
    if let Ok(r) = targets_cache().read() {
        if let Some((ts, pages)) = r.get(&port) {
            if now.saturating_duration_since(*ts) < ttl {
                return Some(pages.clone());
            }
        }
    }
    None
}

fn list_targets_via_browser_ws(port: u16, ws_path: &str) -> Option<Vec<Value>> {
    let base_ws = format!("ws://127.0.0.1:{port}{ws_path}");
    let (sock, next_id, _) = crate::cdp_pool::checkout(&base_ws, 2000).ok()?;
    let mut sess = CdpSession {
        port,
        ws_url: base_ws.clone(),
        session_id: None,
        sock: Some(sock),
        next_id,
        poisoned: false,
        tx_buf: Vec::with_capacity(256),
    };
    let res = sess.call("Target.getTargets", json!({})).ok()?;
    sess.close();
    let items = res["targetInfos"].as_array()?;
    let pages = items
        .iter()
        .filter(|p| p["type"] == "page")
        .filter_map(|p| {
            let tid = p["targetId"].as_str()?;
            Some(json!({
                "id": tid,
                "type": "page",
                "title": p["title"].as_str().unwrap_or(""),
                "url": p["url"].as_str().unwrap_or(""),
                "webSocketDebuggerUrl": format!("{base_ws}#target={tid}")
            }))
        })
        .collect();
    Some(pages)
}

fn list_targets_cached(port: u16, ws_path: Option<&str>) -> Option<Vec<Value>> {
    let now = Instant::now();
    if let Some(hit) = list_targets_cached_at(port, now, TARGETS_CACHE_TTL) {
        return Some(hit);
    }
    let pages = http_get(port, "/json/list")
        .and_then(|list| match serde_json::from_str::<Value>(&list).ok()? {
            Value::Array(pages) => Some(pages),
            _ => None,
        })
        .or_else(|| ws_path.and_then(|wp| list_targets_via_browser_ws(port, wp)))?;
    if let Ok(mut w) = targets_cache().write() {
        w.insert(port, (now, pages.clone()));
    }
    Some(pages)
}

fn candidate_endpoints() -> Vec<(u16, Option<String>)> {
    if let Ok(g) = PORTS_CACHE.get_or_init(|| std::sync::Mutex::new(None)).lock() {
        if let Some((ts, ref ports)) = *g {
            if ts.elapsed() < Duration::from_secs(5) && !ports.is_empty() {
                return ports.clone();
            }
        }
    }
    let ports = candidate_endpoints_uncached();
    if !ports.is_empty() {
        if let Ok(mut g) = PORTS_CACHE.get_or_init(|| std::sync::Mutex::new(None)).lock() {
            *g = Some((Instant::now(), ports.clone()));
        }
    }
    ports
}

fn candidate_endpoints_uncached() -> Vec<(u16, Option<String>)> {
    let mut ports: Vec<(u16, Option<String>)> = Vec::new();
    let parse_dtap = |s: &str| -> Option<(u16, Option<String>)> {
        let mut lines = s.lines();
        let port = lines.next()?.trim().parse::<u16>().ok()?;
        let ws = lines.next().map(|l| l.trim().to_string()).filter(|l| l.starts_with('/'));
        Some((port, ws))
    };
    if let Ok(la) = std::env::var("LOCALAPPDATA") {
        for p in [
            "Google\\Chrome\\User Data",
            "Microsoft\\Edge\\User Data",
            "BraveSoftware\\Brave-Browser\\User Data",
            "Chromium\\User Data",
        ] {
            if let Ok(s) = std::fs::read_to_string(format!("{la}\\{p}\\DevToolsActivePort")) {
                if let Some(ep) = parse_dtap(&s) {
                    ports.push(ep);
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(home) = std::env::var("HOME") {
        for p in [
            "Google/Chrome",
            "Google/Chrome Beta",
            "Microsoft Edge",
            "BraveSoftware/Brave-Browser",
            "Chromium",
            "Arc/User Data",
        ] {
            if let Ok(s) = std::fs::read_to_string(format!("{home}/Library/Application Support/{p}/DevToolsActivePort")) {
                if let Some(ep) = parse_dtap(&s) {
                    ports.push(ep);
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(o) = std::process::Command::new("/bin/ps").args(["-axww", "-o", "args="]).output() {
        for l in String::from_utf8_lossy(&o.stdout).lines() {
            if let Some(i) = l.find("--remote-debugging-port=") {
                let rest = &l[i + 24..];
                if let Ok(p) = rest.split(|c: char| !c.is_ascii_digit()).next().unwrap_or("").parse::<u16>() {
                    if p != 0 && !ports.iter().any(|x| x.0 == p) {
                        ports.push((p, None));
                    }
                }
            }
        }
    }
    if !ports.iter().any(|x| x.0 == 9222) {
        ports.push((9222, None));
    }
    let mut seen = std::collections::HashSet::new();
    ports.retain(|(p, _)| seen.insert(*p));
    ports
}
fn http_get(port: u16, path: &str) -> Option<String> {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(40)).ok()?;
    crate::cdp_pool::configure_tcp_stream(&s, 500);
    write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").ok()?;
    // Chrome keeps the connection open despite "Connection: close": stop at Content-Length.
    let mut buf = Vec::with_capacity(8192);
    let mut chunk = [0u8; 16384];
    loop {
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..i]).to_ascii_lowercase();
            let len = head.lines().find_map(|l| l.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()));
            if let Some(len) = len {
                if buf.len() >= i + 4 + len {
                    break;
                }
            }
        }
    }
    let t = String::from_utf8_lossy(&buf).to_string();
    let (head, body) = t.split_once("\r\n\r\n")?;
    if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
        return None;
    }
    Some(body.to_string())
}

struct CdpSession {
    port: u16,
    ws_url: String,
    session_id: Option<String>,
    sock: Option<tungstenite::WebSocket<TcpStream>>,
    next_id: i64,
    poisoned: bool,
    tx_buf: Vec<u8>,
}

impl CdpSession {
    fn connect_ws(port: u16, ws: &str) -> Option<CdpSession> {
        let (base_ws, target_id) = match ws.split_once("#target=") {
            Some((b, t)) => (b, Some(t)),
            None => (ws, None),
        };
        let Ok((sock, next_id, _, _, session_id)) = crate::cdp_pool::checkout_session(ws, base_ws, 5000) else {
            invalidate_targets_cache(Some(port));
            return None;
        };
        let mut sess = CdpSession {
            port,
            ws_url: ws.to_string(),
            session_id,
            sock: Some(sock),
            next_id,
            poisoned: false,
            tx_buf: Vec::with_capacity(256),
        };
        if let Some(tid) = target_id {
            if sess.session_id.is_none() {
                let Ok(att) = sess.call("Target.attachToTarget", json!({"targetId": tid, "flatten": true})) else {
                    sess.poisoned = true;
                    invalidate_targets_cache(Some(port));
                    return None;
                };
                let sid = att["sessionId"].as_str()?.to_string();
                sess.session_id = Some(sid);
            }
        }
        Some(sess)
    }

    fn connect(title: &str) -> Option<CdpSession> {
        let t = title
            .trim_end_matches(" - Google Chrome")
            .trim_end_matches(" - Microsoft\u{200b} Edge")
            .trim_end_matches(" - Microsoft Edge")
            .trim_end_matches(" - Brave")
            .trim_end_matches(" - Chromium");
        for (port, ws_path) in candidate_endpoints() {
            let Some(pages) = list_targets_cached(port, ws_path.as_deref()) else { continue };
            let page = pages
                .iter()
                .filter(|p| p["type"] == "page")
                .max_by_key(|p| crate::util::fuzzy_score(p["title"].as_str().unwrap_or(""), t))?;
            let ws = page["webSocketDebuggerUrl"].as_str()?;
            if let Some(sess) = Self::connect_ws(port, ws) {
                return Some(sess);
            }
        }
        None
    }
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        crate::cdp_pool::encode_cdp_request(id, method, &params, self.session_id.as_deref(), &mut self.tx_buf)?;
        let payload = String::from_utf8(std::mem::take(&mut self.tx_buf))
            .map_err(|e| format!("cdp utf8 {method}: {e}"))?;
        let sock = self.sock.as_mut().ok_or("cdp socket closed")?;
        let send_res = sock.send(tungstenite::Message::text(payload));
        self.tx_buf = Vec::with_capacity(256);
        if let Err(e) = send_res {
            self.poisoned = true;
            invalidate_targets_cache(Some(self.port));
            return Err(format!("cdp send {method}: {e}"));
        }
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if Instant::now() > deadline {
                self.poisoned = true;
                invalidate_targets_cache(Some(self.port));
                return Err(format!("cdp {method} timed out after 8s"));
            }
            let m = match sock.read() {
                Ok(m) => m,
                Err(e) => {
                    self.poisoned = true;
                    invalidate_targets_cache(Some(self.port));
                    return Err(format!("cdp read {method}: {e}"));
                }
            };
            let txt = m.to_text().unwrap_or("");
            if !txt.contains("\"id\":") {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(txt) else { continue };
            if v["id"] != id {
                continue;
            }
            if let Some(err) = v.get("error") {
                return Err(format!("cdp {method} error: {err}"));
            }
            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    fn call_pipeline(&mut self, calls: &[(&str, Value)]) -> Result<Vec<Value>, String> {
        if calls.is_empty() {
            return Ok(Vec::new());
        }
        let start_id = self.next_id;
        let n = calls.len();
        self.next_id += n as i64;
        let mut buf = std::mem::take(&mut self.tx_buf);
        let sock = self.sock.as_mut().ok_or("cdp socket closed")?;
        for (i, (method, params)) in calls.iter().enumerate() {
            let id = start_id + i as i64;
            crate::cdp_pool::encode_cdp_request(id, method, params, self.session_id.as_deref(), &mut buf)?;
            let text = std::str::from_utf8(&buf).map_err(|e| format!("cdp utf8 {method}: {e}"))?;
            if let Err(e) = sock.write(tungstenite::Message::text(text)) {
                self.tx_buf = buf;
                self.poisoned = true;
                invalidate_targets_cache(Some(self.port));
                return Err(format!("cdp send {method}: {e}"));
            }
        }
        self.tx_buf = buf;
        if let Err(e) = sock.flush() {
            self.poisoned = true;
            invalidate_targets_cache(Some(self.port));
            return Err(format!("cdp flush: {e}"));
        }
        let mut results: Vec<Option<Value>> = vec![None; n];
        let mut remaining = n;
        let mut first_err: Option<String> = None;
        let deadline = Instant::now() + Duration::from_secs(8);
        while remaining > 0 {
            if Instant::now() > deadline {
                self.poisoned = true;
                invalidate_targets_cache(Some(self.port));
                return Err("cdp pipeline timed out after 8s".into());
            }
            let m = match sock.read() {
                Ok(m) => m,
                Err(e) => {
                    self.poisoned = true;
                    invalidate_targets_cache(Some(self.port));
                    return Err(format!("cdp read pipeline: {e}"));
                }
            };
            let txt = m.to_text().unwrap_or("");
            if !txt.contains("\"id\":") {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(txt) else { continue };
            let Some(rid) = v.get("id").and_then(|x| x.as_i64()) else { continue };
            if rid < start_id || rid >= start_id + n as i64 { continue; }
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

    fn viewport_xy(&mut self, doc_rect: RECT, x: i32, y: i32) -> Result<(f64, f64), String> {
        let res = self.call("Runtime.evaluate", json!({"expression": "window.innerWidth", "returnByValue": true}))?;
        let inner_w = res["result"]["value"].as_f64().unwrap_or(0.0);
        if inner_w <= 0.0 {
            return Err("invalid viewport width".into());
        }
        let scale = (doc_rect.right - doc_rect.left).max(1) as f64 / inner_w;
        Ok(((x - doc_rect.left) as f64 / scale, (y - doc_rect.top) as f64 / scale))
    }

    fn close(mut self) {
        if let Some(mut sock) = self.sock.take() {
            if self.poisoned {
                let _ = sock.close(None);
            } else {
                crate::cdp_pool::checkin_session(self.ws_url.clone(), sock, self.next_id, 0, self.session_id.clone());
            }
        }
    }
}

impl Drop for CdpSession {
    fn drop(&mut self) {
        if let Some(mut sock) = self.sock.take() {
            if self.poisoned {
                let _ = sock.close(None);
            } else {
                crate::cdp_pool::checkin_session(self.ws_url.clone(), sock, self.next_id, 0, self.session_id.clone());
            }
        }
    }
}

const JS: &str = r#"(() => {
 const out = []; const vw = innerWidth, vh = innerHeight;
 const sel = 'a[href],button,input,select,textarea,summary,[role=button],[role=link],[role=checkbox],[role=radio],[role=tab],[role=menuitem],[role=option],[role=switch],[contenteditable=""],[contenteditable=true],[onclick],[tabindex]:not([tabindex="-1"])';
 const seen = new Set();
 for (const e of document.querySelectorAll(sel)) {
  const r = e.getBoundingClientRect(); if (r.width < 2 || r.height < 2 || r.bottom < 0 || r.right < 0 || r.top > vh || r.left > vw) continue;
  const st = getComputedStyle(e); if (st.visibility === 'hidden' || st.display === 'none' || +st.opacity === 0) continue;
  seen.add(e);
  const tag = e.tagName.toLowerCase(); const role = e.getAttribute('role');
  const kind = role || ({a:'link',input:(e.type==='checkbox'?'check box':e.type==='radio'?'radio button':'edit'),textarea:'edit',select:'combo box',summary:'button'}[tag] || tag);
  const name = (e.getAttribute('aria-label') || e.innerText || e.value || e.placeholder || e.title || e.alt || '').trim().replace(/\s+/g,' ').slice(0,160);
  const act = /edit|textbox|searchbox/.test(kind) || e.isContentEditable ? 'type' : /check|radio|switch/.test(kind) ? 'toggle' : /option|tab|combo/.test(kind) ? 'select' : 'click';
  out.push([kind, name, r.left, r.top, r.width, r.height, act]);
 }
 const tw = document.createTreeWalker(document.body || document.documentElement, NodeFilter.SHOW_TEXT);
 let n, k = 0;
 while ((n = tw.nextNode()) && k < 1500) {
  const t = n.textContent.trim().replace(/\s+/g,' '); if (t.length < 2) continue;
  const p = n.parentElement; if (!p) continue; let skip = false; for (let a = p; a; a = a.parentElement) if (seen.has(a)) { skip = true; break; } if (skip) continue;
  const r = p.getBoundingClientRect(); if (r.width < 1 || r.height < 1 || r.bottom < 0 || r.top > vh) continue;
  out.push(['text', t.slice(0,300), r.left, r.top, r.width, r.height, '']); k++;
 }
 return JSON.stringify({url: location.href, w: vw, els: out});
})()"#;

/// Reads the DOM of the page whose title best matches `title`, if a DevTools port is reachable.
pub fn read_page(title: &str) -> Option<CdpPage> {
    let mut sess = CdpSession::connect(title)?;
    let v = sess.call("Runtime.evaluate", json!({"expression": JS, "returnByValue": true})).ok()?;
    sess.close();
    let s = v["result"]["value"].as_str()?;
    let d: Value = serde_json::from_str(s).ok()?;
    let els = d["els"]
        .as_array()?
        .iter()
        .filter_map(|e| {
            let a = e.as_array()?;
            Some(CdpEl {
                kind: a[0].as_str()?.to_string(),
                name: a[1].as_str()?.to_string(),
                x: a[2].as_f64()?,
                y: a[3].as_f64()?,
                w: a[4].as_f64()?,
                h: a[5].as_f64()?,
                action: match a[6].as_str()? {
                    "type" => Some("type"),
                    "toggle" => Some("toggle"),
                    "select" => Some("select"),
                    "click" => Some("click"),
                    _ => None,
                },
            })
        })
        .collect();
    Some(CdpPage {
        url: d["url"].as_str().unwrap_or("").to_string(),
        inner_w: d["w"].as_f64().unwrap_or(1.0),
        els,
    })
}

/// Dispatches a background mouse click (or hover if clicks == 0) via CDP Input.dispatchMouseEvent.
pub fn click(title: &str, doc_rect: RECT, x: i32, y: i32, button: &str, clicks: u32) -> Result<String, String> {
    let mut sess = CdpSession::connect(title).ok_or("no DevTools page found")?;
    let (vx, vy) = sess.viewport_xy(doc_rect, x, y)?;
    let (cdp_btn, mask) = match button {
        "right" => ("right", 2),
        "middle" => ("middle", 4),
        _ => ("left", 1),
    };
    let mut events: Vec<(&str, Value)> = Vec::with_capacity(1 + (clicks as usize) * 2);
    events.push(("Input.dispatchMouseEvent", json!({"type": "mouseMoved", "x": vx, "y": vy})));
    for c in 1..=clicks {
        events.push((
            "Input.dispatchMouseEvent",
            json!({"type": "mousePressed", "x": vx, "y": vy, "button": cdp_btn, "buttons": mask, "clickCount": c}),
        ));
        events.push((
            "Input.dispatchMouseEvent",
            json!({"type": "mouseReleased", "x": vx, "y": vy, "button": cdp_btn, "buttons": 0, "clickCount": c}),
        ));
    }
    sess.call_pipeline(&events)?;
    sess.close();
    Ok("CDP Input.dispatchMouseEvent".into())
}

/// Focuses the DOM node at (x, y) via DOM.focus + mouse click, then types via Input.insertText.
pub fn type_text(
    title: &str,
    doc_rect: RECT,
    x: i32,
    y: i32,
    text: &str,
    clear: bool,
    caret: &str,
    press_enter: bool,
) -> Result<String, String> {
    let mut sess = CdpSession::connect(title).ok_or("no DevTools page found")?;
    let (vx, vy) = sess.viewport_xy(doc_rect, x, y)?;

    // Focus the target node via DOM.getNodeForLocation + DOM.focus (and a CDP click for JS handlers).
    if let Ok(loc) = sess.call("DOM.getNodeForLocation", json!({"x": vx.round() as i32, "y": vy.round() as i32})) {
        if let Some(bid) = loc["backendNodeId"].as_i64() {
            let _ = sess.call("DOM.focus", json!({"backendNodeId": bid}));
        }
    }
    // Pipeline click + clear + caret + insertText + Enter into a single WebSocket flush (1 RTT instead of 6-11).
    let mut events: Vec<(&str, Value)> = Vec::with_capacity(11);
    events.push(("Input.dispatchMouseEvent", json!({"type": "mousePressed", "x": vx, "y": vy, "button": "left", "buttons": 1, "clickCount": 1})));
    events.push(("Input.dispatchMouseEvent", json!({"type": "mouseReleased", "x": vx, "y": vy, "button": "left", "buttons": 0, "clickCount": 1})));

    if clear {
        #[cfg(target_os = "macos")]
        let sel_mod = 4; // Meta (Cmd) on macOS
        #[cfg(not(target_os = "macos"))]
        let sel_mod = 2; // Ctrl on Windows/Linux
        events.push(("Input.dispatchKeyEvent", json!({"type": "rawKeyDown", "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 65, "modifiers": sel_mod})));
        events.push(("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 65, "modifiers": sel_mod})));
        events.push(("Input.dispatchKeyEvent", json!({"type": "rawKeyDown", "key": "Backspace", "code": "Backspace", "windowsVirtualKeyCode": 8})));
        events.push(("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": "Backspace", "code": "Backspace", "windowsVirtualKeyCode": 8})));
    }
    match caret {
        "start" => {
            events.push(("Input.dispatchKeyEvent", json!({"type": "rawKeyDown", "key": "Home", "code": "Home", "windowsVirtualKeyCode": 36})));
            events.push(("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": "Home", "code": "Home", "windowsVirtualKeyCode": 36})));
        }
        "end" => {
            events.push(("Input.dispatchKeyEvent", json!({"type": "rawKeyDown", "key": "End", "code": "End", "windowsVirtualKeyCode": 35})));
            events.push(("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": "End", "code": "End", "windowsVirtualKeyCode": 35})));
        }
        _ => {}
    }

    if !text.is_empty() {
        events.push(("Input.insertText", json!({"text": text})));
    }
    if press_enter {
        events.push(("Input.dispatchKeyEvent", json!({"type": "rawKeyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "text": "\r"})));
        events.push(("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13})));
    }
    sess.call_pipeline(&events)?;
    sess.close();
    Ok(if press_enter { "CDP DOM.focus+Input.insertText+Enter" } else { "CDP DOM.focus+Input.insertText" }.into())
}

/// Dispatches a background mouse wheel scroll via CDP Input.dispatchMouseEvent.
pub fn scroll(title: &str, doc_rect: RECT, x: i32, y: i32, horiz: bool, amount: i32) -> Result<String, String> {
    let mut sess = CdpSession::connect(title).ok_or("no DevTools page found")?;
    let (vx, vy) = sess.viewport_xy(doc_rect, x, y)?;
    let (dx, dy) = if horiz { ((amount * 120) as f64, 0.0) } else { (0.0, (-amount * 120) as f64) };
    sess.call(
        "Input.dispatchMouseEvent",
        json!({"type": "mouseWheel", "x": vx, "y": vy, "deltaX": dx, "deltaY": dy}),
    )?;
    sess.close();
    Ok("CDP mouseWheel".into())
}


/// Dispatches a keyboard shortcut (e.g. "ctrl+a", "ctrl+l", "enter", "escape", "tab") via CDP.
pub fn shortcut(title: &str, shortcut: &str) -> Result<String, String> {
    let mut sess = CdpSession::connect(title).ok_or("no DevTools page found")?;
    let mut mods = 0i32;
    let mut key_tok = "";
    for part in shortcut.split('+') {
        let p = part.trim().to_ascii_lowercase();
        match p.as_str() {
            "alt" => mods |= 1,
            "ctrl" | "control" => mods |= 2,
            "win" | "meta" | "cmd" => mods |= 4,
            "shift" => mods |= 8,
            _ => key_tok = part.trim(),
        }
    }
    let lower = key_tok.to_ascii_lowercase();
    let (key, code, vk, txt): (String, String, i32, Option<&str>) = match lower.as_str() {
        "enter" | "return" => ("Enter".into(), "Enter".into(), 13, Some("\r")),
        "tab" => ("Tab".into(), "Tab".into(), 9, Some("\t")),
        "esc" | "escape" => ("Escape".into(), "Escape".into(), 27, None),
        "backspace" | "back" => ("Backspace".into(), "Backspace".into(), 8, None),
        "delete" | "del" => ("Delete".into(), "Delete".into(), 46, None),
        "space" => (" ".into(), "Space".into(), 32, Some(" ")),
        "up" => ("ArrowUp".into(), "ArrowUp".into(), 38, None),
        "down" => ("ArrowDown".into(), "ArrowDown".into(), 40, None),
        "left" => ("ArrowLeft".into(), "ArrowLeft".into(), 37, None),
        "right" => ("ArrowRight".into(), "ArrowRight".into(), 39, None),
        "home" => ("Home".into(), "Home".into(), 36, None),
        "end" => ("End".into(), "End".into(), 35, None),
        "pageup" | "pgup" => ("PageUp".into(), "PageUp".into(), 33, None),
        "pagedown" | "pgdn" => ("PageDown".into(), "PageDown".into(), 34, None),
        s if s.len() == 1 => {
            let ch = s.chars().next().unwrap();
            let up = ch.to_ascii_uppercase();
            let code = if up.is_ascii_alphabetic() { format!("Key{up}") } else if up.is_ascii_digit() { format!("Digit{up}") } else { s.to_string() };
            (s.to_string(), code, up as i32, None)
        }
        _ => return Err(format!("unsupported CDP key '{key_tok}'")),
    };
    let mut down = json!({"type": "rawKeyDown", "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": mods});
    if let Some(t) = txt {
        down["text"] = json!(t);
    }
    sess.call_pipeline(&[
        ("Input.dispatchKeyEvent", down),
        ("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": mods})),
    ])?;
    sess.close();
    Ok("CDP Input.dispatchKeyEvent".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cdp_live_roundtrip_when_devtools_available() {
        // Only runs when a local DevTools port is open with a test page titled "CDP-BG-TEST".
        let Some(page) = read_page("CDP-BG-TEST") else { return };
        if !page.url.contains("data:") && !page.url.contains("127.0.0.1") {
            return;
        }
        let doc_rect = RECT { left: 0, top: 0, right: page.inner_w.round() as i32, bottom: 800 };
        let input_el = page.els.iter().find(|e| e.kind == "edit").expect("edit el");
        let btn_el = page.els.iter().find(|e| e.kind == "button").expect("button el");
        let ix = (input_el.x + input_el.w / 2.0) as i32;
        let iy = (input_el.y + input_el.h / 2.0) as i32;
        let bx = (btn_el.x + btn_el.w / 2.0) as i32;
        let by = (btn_el.y + btn_el.h / 2.0) as i32;

        let how_t = type_text("CDP-BG-TEST", doc_rect, ix, iy, "hello cdp", true, "idle", false).expect("type");
        assert!(how_t.contains("CDP"));
        let how_c = click("CDP-BG-TEST", doc_rect, bx, by, "left", 1).expect("click");
        assert!(how_c.contains("CDP"));

        let page2 = read_page("CDP-BG-TEST").expect("re-read");
        assert!(page2.els.iter().any(|e| e.name.contains("SUBMITTED:hello cdp")), "els={:?}", page2.els.iter().map(|e| &e.name).collect::<Vec<_>>());
    }

    #[test]
    fn test_cdp_targets_rwlock_cache_hit_ttl_and_invalidation() {
        let port = 59222u16;
        let other_port = 59223u16;
        let t0 = Instant::now();
        {
            let mut w = targets_cache().write().unwrap();
            w.insert(port, (t0, vec![json!({"type": "page", "title": "Tab A"})]));
            w.insert(other_port, (t0, vec![json!({"type": "page", "title": "Tab B"})]));
        }
        // Cache hit within 2s TTL
        let hit = list_targets_cached_at(port, t0 + Duration::from_millis(500), TARGETS_CACHE_TTL);
        assert_eq!(hit.unwrap()[0]["title"], "Tab A");

        // Cache miss after 2s TTL expiry
        let expired = list_targets_cached_at(port, t0 + Duration::from_secs(3), TARGETS_CACHE_TTL);
        assert!(expired.is_none());

        // Per-port invalidation only evicts targeted port
        invalidate_targets_cache(Some(port));
        assert!(list_targets_cached_at(port, t0 + Duration::from_millis(100), TARGETS_CACHE_TTL).is_none());
        assert!(list_targets_cached_at(other_port, t0 + Duration::from_millis(100), TARGETS_CACHE_TTL).is_some());

        // Full invalidation clears remaining ports
        invalidate_targets_cache(None);
        assert!(list_targets_cached_at(other_port, t0 + Duration::from_millis(100), TARGETS_CACHE_TTL).is_none());
    }
}

/// Opens a pooled DevTools session on the page whose title is the window's title (exact match only:
/// typing must never land in another tab or browser).
fn connect_exact(title: &str) -> Option<CdpSession> {
    let t = title.trim_end_matches(" - Google Chrome").trim_end_matches(" - Microsoft\u{200b} Edge").trim_end_matches(" - Microsoft Edge").trim();
    if t.is_empty() {
        return None;
    }
    for (port, ws_path) in candidate_endpoints() {
        let Some(pages) = list_targets_cached(port, ws_path.as_deref()) else { continue };
        let mut same = pages.iter().filter(|p| p["type"] == "page" && p["title"].as_str().map(|x| x.trim() == t).unwrap_or(false));
        let Some(page) = same.next() else { continue };
        if same.next().is_some() {
            continue; // two tabs with this title: ambiguous
        }
        let ws = page["webSocketDebuggerUrl"].as_str()?;
        if let Some(sess) = CdpSession::connect_ws(port, ws) {
            return Some(sess);
        }
    }
    None
}

/// Types into the page's focused field like real typing (Input.insertText fires beforeinput/input,
/// so React/Vue controlled inputs keep their state). Returns the field's value afterwards, or None
/// when no DevTools port is open or no editable field has focus.
pub fn insert_text(title: &str, text: &str, clear: bool, caret: &str) -> Option<String> {
    let mut sess = connect_exact(title)?;
    let prep = format!(
        r#"(() => {{ const e = document.activeElement; if (!e) return 'none';
 const edit = e.isContentEditable || /^(input|textarea)$/i.test(e.tagName); if (!edit) return 'none';
 const c = {clear}, k = {caret:?};
 if (c) {{ if (e.select) e.select(); else document.execCommand('selectAll'); }}
 else if (e.setSelectionRange && (k === 'start' || k === 'end')) {{ const p = k === 'start' ? 0 : (e.value || '').length; try {{ e.setSelectionRange(p, p); }} catch (_) {{}} }}
 return 'ok'; }})()"#
    );
    let r = sess.call("Runtime.evaluate", json!({"expression": prep, "returnByValue": true})).ok()?;
    if r["result"]["value"] != "ok" {
        sess.close();
        return None;
    }
    let read_expr = "(() => { const e = document.activeElement; return e ? (e.value !== undefined ? e.value : e.innerText) : null })()";
    let mut pipe: Vec<(&str, Value)> = Vec::with_capacity(3);
    if clear && text.is_empty() {
        pipe.push(("Input.dispatchKeyEvent", json!({"type": "keyDown", "key": "Backspace", "code": "Backspace", "windowsVirtualKeyCode": 8})));
        pipe.push(("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": "Backspace", "code": "Backspace", "windowsVirtualKeyCode": 8})));
    } else {
        pipe.push(("Input.insertText", json!({"text": text})));
    }
    pipe.push(("Runtime.evaluate", json!({"expression": read_expr, "returnByValue": true})));
    let mut results = sess.call_pipeline(&pipe).ok()?;
    sess.close();
    let last = results.pop()?;
    last["result"]["value"].as_str().map(String::from)
}
