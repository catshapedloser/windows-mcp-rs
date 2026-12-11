//! Optional fast path: if a local Chrome/Edge DevTools Protocol port is open, read the page DOM
//! directly (one Runtime.evaluate) instead of walking UIA.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use serde_json::{json, Value};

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

fn candidate_ports() -> Vec<u16> {
    let mut ports = Vec::new();
    if let Ok(la) = std::env::var("LOCALAPPDATA") {
        for p in [
            "Google\\Chrome\\User Data",
            "Microsoft\\Edge\\User Data",
            "BraveSoftware\\Brave-Browser\\User Data",
            "Chromium\\User Data",
        ] {
            if let Ok(s) = std::fs::read_to_string(format!("{la}\\{p}\\DevToolsActivePort")) {
                if let Some(port) = s.lines().next().and_then(|l| l.trim().parse().ok()) {
                    ports.push(port);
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
                if let Some(port) = s.lines().next().and_then(|l| l.trim().parse().ok()) {
                    ports.push(port);
                }
            }
        }
    }
    ports.push(9222);
    ports.dedup();
    ports
}

fn http_get(port: u16, path: &str) -> Option<String> {
    let addr = format!("127.0.0.1:{port}").parse().ok()?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(40)).ok()?;
    s.set_read_timeout(Some(Duration::from_millis(500))).ok()?;
    write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").ok()?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).ok()?;
    let t = String::from_utf8_lossy(&buf).to_string();
    t.split_once("\r\n\r\n").map(|(_, b)| b.to_string())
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
    for port in candidate_ports() {
        let Some(list) = http_get(port, "/json/list") else { continue };
        let Ok(Value::Array(pages)) = serde_json::from_str::<Value>(&list) else { continue };
        let t = title.trim_end_matches(" - Google Chrome").trim_end_matches(" - Microsoft\u{200b} Edge").trim_end_matches(" - Microsoft Edge");
        let page = pages
            .iter()
            .filter(|p| p["type"] == "page")
            .max_by_key(|p| crate::util::fuzzy_score(p["title"].as_str().unwrap_or(""), t))?;
        let ws = page["webSocketDebuggerUrl"].as_str()?;
        let url = url::Url::parse(ws).ok()?;
        let addr = format!("{}:{}", url.host_str()?, url.port()?);
        let stream = TcpStream::connect_timeout(&addr.parse().ok()?, Duration::from_millis(100)).ok()?;
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        let (mut sock, _) = tungstenite::client::client(ws, stream).ok()?;
        let req = json!({"id": 1, "method": "Runtime.evaluate", "params": {"expression": JS, "returnByValue": true}});
        sock.send(tungstenite::Message::text(req.to_string())).ok()?;
        loop {
            let m = sock.read().ok()?;
            let Ok(v) = serde_json::from_str::<Value>(m.to_text().unwrap_or("")) else { continue };
            if v["id"] != 1 {
                continue;
            }
            let _ = sock.close(None);
            let s = v["result"]["result"]["value"].as_str()?;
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
            return Some(CdpPage { url: d["url"].as_str().unwrap_or("").to_string(), inner_w: d["w"].as_f64().unwrap_or(1.0), els });
        }
    }
    None
}
