//! Live Activity Timeline web UI (`GET /ui`), real-time SSE stream (`GET /ui/events`),
//! JSON history (`GET /ui/history`), and live control endpoint (`POST /ui/control`).
//! Styled in the exact same RGB sub-pixel halftone dot-matrix aesthetic as the desktop overlay.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Json};
use serde::Deserialize;
use serde_json::json;

use crate::control::RunState;
use crate::AppState;

pub async fn index() -> Html<&'static str> {
    Html(UI_HTML)
}

pub async fn history(State(st): State<Arc<AppState>>) -> impl IntoResponse {
    let items = st.control.recent(200);
    Json(json!({
        "state": st.control.state().as_str(),
        "theme": st.control.theme(),
        "computer": st.control.computer(),
        "step_count": st.control.step_count(),
        "elapsed_secs": st.control.elapsed_secs(),
        "items": items,
    }))
}

#[derive(Deserialize)]
pub struct ControlReq {
    pub action: Option<String>,
    pub theme: Option<String>,
}

pub async fn post_control(State(st): State<Arc<AppState>>, Json(req): Json<ControlReq>) -> impl IntoResponse {
    if let Some(act) = req.action.as_deref() {
        match act {
            "pause" => st.control.set_state(RunState::Paused),
            "resume" | "run" | "running" => st.control.set_state(RunState::Running),
            "stop" => st.control.set_state(RunState::Stopped),
            "toggle_pause" => {
                st.control.toggle_pause();
            }
            _ => {}
        }
    }
    if let Some(th) = req.theme.as_deref() {
        let clean = crate::overlay_draw::Theme::parse(th).name();
        st.control.set_theme(clean);
    }
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "state": st.control.state().as_str(),
            "theme": st.control.theme(),
        })),
    )
}

struct SseStream(tokio::sync::mpsc::Receiver<Result<Event, Infallible>>);

impl futures_core::Stream for SseStream {
    type Item = Result<Event, Infallible>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

pub async fn sse_events(State(st): State<Arc<AppState>>) -> impl IntoResponse {
    let mut rx = st.control.subscribe();
    let (tx, mrx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(64);
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(rec) => {
                    if let Ok(s) = serde_json::to_string(&rec) {
                        if tx.send(Ok(Event::default().event("action").data(s))).await.is_err() {
                            break;
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    Sse::new(SseStream(mrx)).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("ping"))
}

const UI_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Gemini Activity Timeline · windows-mcp-rs</title>
<style>
  :root {
    --bg: #0f0e16; --panel: rgba(24, 21, 36, 0.86); --border: rgba(198, 132, 255, 0.28);
    --accent: #c684ff; --accent2: #52a8ff; --accent3: #4cf5a8; --pink: #ff5276;
    --text: #f4f1ff; --muted: #9e96ba;
  }
  body[data-theme="pastel"] { --accent: #ff9cc4; --accent2: #8ec6ff; --accent3: #8ef2c8; --border: rgba(255,156,196,0.32); }
  body[data-theme="neon"]   { --accent: #48ebff; --accent2: #ba48ff; --accent3: #28ffaf; --border: rgba(72,235,255,0.36); }
  body[data-theme="sakura"] { --accent: #ff98c2; --accent2: #e0a8ff; --accent3: #ffc6ac; --border: rgba(255,152,194,0.34); }
  * { box-sizing: border-box; }
  body {
    margin: 0; font-family: ui-sans-serif, system-ui, -apple-system, Segoe UI, sans-serif;
    background-color: var(--bg); color: var(--text); min-height: 100vh;
    background-image:
      radial-gradient(circle at 2px 2px, rgba(255,82,118,0.16) 1px, transparent 0),
      radial-gradient(circle at 6px 6px, rgba(76,245,168,0.14) 1px, transparent 0),
      radial-gradient(circle at 10px 2px, rgba(82,168,255,0.16) 1px, transparent 0),
      radial-gradient(circle at 14px 6px, rgba(198,112,255,0.16) 1px, transparent 0);
    background-size: 16px 8px;
  }
  .wrap { max-width: 1120px; margin: 0 auto; padding: 22px 20px 60px; }
  .topbar {
    display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 14px;
    padding: 16px 20px; border-radius: 18px; background: var(--panel);
    border: 1px solid var(--border); backdrop-filter: blur(14px);
    box-shadow: 0 12px 40px rgba(0,0,0,0.45), inset 0 1px 0 rgba(255,255,255,0.08);
  }
  .brand { display: flex; align-items: center; gap: 12px; }
  .paw { width: 34px; height: 34px; border-radius: 12px; background: linear-gradient(135deg, var(--pink), var(--accent), var(--accent2)); display: grid; place-items: center; font-size: 18px; box-shadow: 0 0 18px rgba(198,132,255,0.45); }
  .title { font-weight: 700; font-size: 17px; }
  .sub { font-size: 12px; color: var(--muted); }
  .controls { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
  button, select, input {
    background: rgba(34, 30, 52, 0.92); color: var(--text); border: 1px solid var(--border);
    border-radius: 10px; padding: 7px 12px; font-size: 13px; cursor: pointer; transition: 0.15s;
  }
  button:hover { border-color: var(--accent); transform: translateY(-1px); }
  button.stop { background: rgba(185, 42, 76, 0.85); border-color: rgba(255,140,165,0.5); }
  button.resume { background: rgba(46, 168, 118, 0.85); border-color: rgba(130,255,195,0.5); }
  .badge { padding: 4px 10px; border-radius: 999px; font-size: 12px; font-weight: 600; text-transform: uppercase; letter-spacing: 0.6px; }
  .badge.running { background: rgba(76,245,168,0.16); color: var(--accent3); border: 1px solid rgba(76,245,168,0.4); }
  .badge.paused  { background: rgba(255,206,92,0.18); color: #ffd470; border: 1px solid rgba(255,206,92,0.45); }
  .badge.stopped { background: rgba(255,82,118,0.18); color: #ff8aa4; border: 1px solid rgba(255,82,118,0.45); }
  .stats { display: grid; grid-template-columns: repeat(auto-fit, minmax(180px, 1fr)); gap: 12px; margin: 16px 0; }
  .card { background: var(--panel); border: 1px solid var(--border); border-radius: 14px; padding: 14px 16px; }
  .card .k { font-size: 11px; color: var(--muted); text-transform: uppercase; letter-spacing: 0.7px; }
  .card .v { font-size: 22px; font-weight: 700; margin-top: 4px; color: var(--text); }
  .filters { display: flex; flex-wrap: wrap; gap: 10px; margin-bottom: 14px; }
  .filters input { flex: 1; min-width: 220px; cursor: text; }
  .timeline { display: flex; flex-direction: column; gap: 10px; }
  .item { background: var(--panel); border: 1px solid var(--border); border-left: 4px solid var(--accent); border-radius: 12px; padding: 12px 15px; }
  .item.err { border-left-color: var(--pink); background: rgba(48, 18, 28, 0.85); }
  .item-head { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 8px; }
  .tool-name { font-weight: 700; color: var(--accent); font-size: 14px; }
  .item.err .tool-name { color: #ff8ca4; }
  .meta { font-size: 12px; color: var(--muted); display: flex; gap: 10px; align-items: center; }
  .dur { padding: 2px 7px; border-radius: 6px; background: rgba(255,255,255,0.06); color: var(--accent2); font-family: ui-monospace, monospace; }
  .args { font-family: ui-monospace, monospace; font-size: 12px; color: #d4cce8; margin-top: 6px; word-break: break-word; }
  .preview { margin-top: 8px; padding: 8px 10px; border-radius: 8px; background: rgba(10, 9, 16, 0.72); font-family: ui-monospace, monospace; font-size: 12px; color: #c7c0dc; white-space: pre-wrap; max-height: 140px; overflow: auto; }
  .empty { text-align: center; padding: 48px 20px; color: var(--muted); border: 1px dashed var(--border); border-radius: 14px; }
</style>
</head>
<body data-theme="halftone">
<div class="wrap">
  <div class="topbar">
    <div class="brand">
      <div class="paw">&#x1F43E;</div>
      <div>
        <div class="title">Gemini Activity Timeline</div>
        <div class="sub"><span id="comp">Windows-PC</span> · Live background automation feed</div>
      </div>
    </div>
    <div class="controls">
      <span id="stateBadge" class="badge running">running</span>
      <select id="themeSel" title="Overlay & UI Theme">
        <option value="halftone">Halftone RGB</option>
        <option value="pastel">Pastel</option>
        <option value="neon">Neon</option>
        <option value="sakura">Sakura</option>
      </select>
      <button id="pauseBtn">Pause</button>
      <button id="stopBtn" class="stop">Stop</button>
    </div>
  </div>
  <div class="stats">
    <div class="card"><div class="k">Total Actions</div><div class="v" id="stTotal">0</div></div>
    <div class="card"><div class="k">Median Latency</div><div class="v" id="stMed">-</div></div>
    <div class="card"><div class="k">Errors</div><div class="v" id="stErr">0</div></div>
    <div class="card"><div class="k">Live Feed</div><div class="v" id="stSse">Connecting</div></div>
  </div>
  <div class="filters">
    <input id="q" placeholder="Filter by tool, args, or result text...">
    <select id="statusF"><option value="all">All statuses</option><option value="ok">OK only</option><option value="err">Errors only</option></select>
  </div>
  <div id="timeline" class="timeline"><div class="empty">Waiting for tool activity...</div></div>
</div>
<script>
let items = [], runState = 'running';
const fmtTime = ms => new Date(ms).toLocaleTimeString([], {hour:'2-digit', minute:'2-digit', second:'2-digit'});
const esc = s => String(s || '').replace(/[&<>]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;'}[c]));
function updateStats() {
  document.getElementById('stTotal').textContent = items.length;
  document.getElementById('stErr').textContent = items.filter(x => x.is_error).length;
  if (items.length) { const ds = items.map(x => x.duration_ms).sort((a,b)=>a-b); document.getElementById('stMed').textContent = ds[Math.floor(ds.length/2)] + ' ms'; }
}
function updateStateUI(st) {
  runState = st;
  const b = document.getElementById('stateBadge'); b.textContent = st; b.className = 'badge ' + st;
  const pb = document.getElementById('pauseBtn'); pb.textContent = st === 'paused' ? 'Resume' : 'Pause'; pb.className = st === 'paused' ? 'resume' : '';
  const sb = document.getElementById('stopBtn'); sb.textContent = st === 'stopped' ? 'Resume' : 'Stop'; sb.className = st === 'stopped' ? 'resume' : 'stop';
}
function render() {
  updateStats();
  const q = document.getElementById('q').value.trim().toLowerCase();
  const sf = document.getElementById('statusF').value;
  const filtered = items.filter(it => {
    if (sf === 'ok' && it.is_error) return false;
    if (sf === 'err' && !it.is_error) return false;
    return !q || (it.tool + ' ' + it.args_summary + ' ' + it.result_preview).toLowerCase().includes(q);
  });
  const el = document.getElementById('timeline');
  if (!filtered.length) { el.innerHTML = '<div class="empty">No matching actions yet.</div>'; return; }
  el.innerHTML = filtered.slice(0, 120).map(it => `<div class="item ${it.is_error ? 'err' : ''}"><div class="item-head"><span class="tool-name">#${it.id} ${esc(it.tool)}</span><div class="meta"><span>${esc(it.computer)}</span><span class="dur">${it.duration_ms} ms</span><span>${fmtTime(it.ts_ms)}</span></div></div>${it.args_summary ? `<div class="args">${esc(it.args_summary)}</div>` : ''}${it.result_preview ? `<div class="preview">${esc(it.result_preview)}</div>` : ''}</div>`).join('');
}
async function sendControl(payload) {
  const r = await fetch('/ui/control', { method:'POST', headers:{'Content-Type':'application/json'}, body:JSON.stringify(payload) });
  const d = await r.json(); updateStateUI(d.state); document.body.dataset.theme = d.theme; document.getElementById('themeSel').value = d.theme;
}
document.getElementById('pauseBtn').onclick = () => sendControl({action: runState === 'paused' ? 'resume' : 'pause'});
document.getElementById('stopBtn').onclick = () => sendControl({action: runState === 'stopped' ? 'resume' : 'stop'});
document.getElementById('themeSel').onchange = e => sendControl({theme: e.target.value});
document.getElementById('q').oninput = render; document.getElementById('statusF').onchange = render;
fetch('/ui/history').then(r => r.json()).then(d => {
  document.getElementById('comp').textContent = d.computer || 'Windows-PC';
  updateStateUI(d.state || 'running'); document.body.dataset.theme = d.theme || 'halftone'; document.getElementById('themeSel').value = d.theme || 'halftone';
  items = d.items || []; render();
});
const es = new EventSource('/ui/events');
es.onopen = () => { document.getElementById('stSse').textContent = 'Live'; };
es.onerror = () => { document.getElementById('stSse').textContent = 'Reconnecting'; };
es.addEventListener('action', ev => { try { items.unshift(JSON.parse(ev.data)); if (items.length > 300) items.pop(); render(); } catch (_) {} });
</script>
</body>
</html>
"#;

/// The dashboard shows what the agent typed and can pause/stop it, so it is only served to the
/// machine itself: loopback peer, loopback Host header, and no reverse-proxy (Tailscale/Funnel) headers.
pub async fn local_only(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let hd = req.headers();
    let host = hd.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let host_name = host.rsplit_once(':').map(|(h, p)| if p.chars().all(|c| c.is_ascii_digit()) { h } else { host }).unwrap_or(host);
    let host_ok = matches!(host_name, "localhost" | "127.0.0.1" | "[::1]");
    let proxied = ["x-forwarded-for", "x-forwarded-host", "forwarded", "tailscale-user-login"].iter().any(|h| hd.contains_key(*h));
    if !peer.ip().is_loopback() || !host_ok || proxied {
        return (StatusCode::FORBIDDEN, "the /ui dashboard is only available on this computer (http://127.0.0.1:<port>/ui)").into_response();
    }
    next.run(req).await
}
