//! MCP Streamable HTTP transport (JSON responses), JSON-RPC dispatch.

use std::sync::{Arc, OnceLock};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::AppState;

/// Exact tools/list result captured from the stock Python windows-mcp (schema parity).
static TOOLS_JSON: &str = include_str!("../baseline/tools_list.json");
static INIT_JSON: &str = include_str!("../baseline/initialize.json");
const SUPPORTED: &[&str] = &["2026-07-28", "2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub fn tools_list() -> &'static Value {
    static T: OnceLock<Value> = OnceLock::new();
    T.get_or_init(|| {
        #[allow(unused_mut)]
        let mut v: Value = serde_json::from_str(TOOLS_JSON).expect("tools_list.json");
        if let Some(t) = v.get_mut("tools").and_then(|t| t.as_array_mut()) {
            crate::tools::patch_tool_list(t);
            t.push(crate::tools::report_problem_tool());
        }
        #[cfg(target_os = "macos")]
        crate::mac::patch_tool_descriptions(&mut v);
        v
    })
}

/// Tools whose schema has an outputSchema (FastMCP wraps their result as {"result": ...}).
pub fn wraps_result(name: &str) -> bool {
    tools_list()["tools"]
        .as_array()
        .map(|a| a.iter().any(|t| t["name"] == name && t.get("outputSchema").is_some()))
        .unwrap_or(false)
}

/// Hidden diagnostic tool, listed only with `[rust] media_probe = true`.
fn media_probe_tool() -> Value {
    json!({
        "name": "MediaProbe",
        "title": "MediaProbe",
        "description": "Diagnostic probe returning a specific MCP content shape (image, audio, resource_blob_image, resource_blob_audio, resource_blob_video, resource_text, resource_link, url_text).",
        "inputSchema": {"type": "object", "properties": {"shape": {"type": "string"}}, "required": ["shape"], "additionalProperties": false}
    })
}

fn init_result(st: &AppState, client_version: Option<&str>) -> Value {
    let base: Value = serde_json::from_str(INIT_JSON).expect("initialize.json");
    let pv = client_version.filter(|v| SUPPORTED.contains(v)).unwrap_or("2025-06-18");
    #[cfg(target_os = "macos")]
    let instructions = json!("\nThis MCP server controls a macOS desktop (the tool names follow windows-mcp): Snapshot lists the\nAccessibility tree with [id:N] labels, Click/Type/Scroll act on them, PowerShell runs shell commands.\n");
    #[cfg(not(target_os = "macos"))]
    let instructions = base["instructions"].clone();
    let instructions = match &st.hub {
        Some(h) => json!(format!("{}{}", instructions.as_str().unwrap_or(""), crate::hub::instructions(h))),
        None => instructions,
    };
    json!({
        "protocolVersion": pv,
        "capabilities": base["capabilities"],
        "serverInfo": base["serverInfo"],
        "instructions": instructions,
    })
}

fn read_resource(st: &AppState, uri: &str) -> Result<(&'static str, String), String> {
    match uri {
        "wmcp://fleet/status" => {
            let v = match &st.hub {
                Some(h) => h.fleet_cache_json(),
                None => json!({"host": st.control.computer(), "os": std::env::consts::OS, "version": env!("CARGO_PKG_VERSION"), "role": "standalone"}),
            };
            Ok(("application/json", serde_json::to_string_pretty(&v).unwrap_or_default()))
        }
        "wmcp://diagnostics" => {
            let (p_open, p_hits, p_misses, p_reconn) = crate::cdp_pool::stats();
            let v = json!({
                "version": env!("CARGO_PKG_VERSION"),
                "computer": st.control.computer(),
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
                "uptime_secs": st.control.elapsed_secs(),
                "state": st.control.state().as_str(),
                "disk_health": crate::sysinfo::check_disk_space(),
                "cdp_pool": {"open": p_open, "hits": p_hits, "misses": p_misses, "reconnects": p_reconn},
                "agent_opened_tabs": crate::browser::agent_opened_tabs_count(),
                "learned_fixes_count": crate::agent::learned_fixes_count(&st.cfg.dir),
            });
            Ok(("application/json", serde_json::to_string_pretty(&v).unwrap_or_default()))
        }
        "wmcp://site-memory" => {
            let p = st.cfg.dir.join("site_memory.json");
            let txt = std::fs::read_to_string(&p).unwrap_or_else(|_| "{}".into());
            Ok(("application/json", txt))
        }
        _ => Err(format!("Unknown resource URI: {uri}")),
    }
}

fn list_prompts(st: &AppState) -> Value {
    let p = st.cfg.dir.join("macros.json");
    let map: std::collections::BTreeMap<String, Vec<Value>> = std::fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let prompts: Vec<Value> = map
        .iter()
        .map(|(k, steps)| {
            json!({
                "name": format!("macro:{k}"),
                "description": format!("Saved Batch macro '{k}' ({} steps)", steps.len()),
                "arguments": []
            })
        })
        .collect();
    json!({"prompts": prompts})
}

fn get_prompt(st: &AppState, name: &str) -> Result<Value, String> {
    let key = name.strip_prefix("macro:").unwrap_or(name);
    let p = st.cfg.dir.join("macros.json");
    let map: std::collections::BTreeMap<String, Vec<Value>> = std::fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let steps = map.get(key).ok_or_else(|| format!("Unknown prompt/macro: {name}"))?;
    Ok(json!({
        "description": format!("Saved Batch macro '{key}'"),
        "messages": [{
            "role": "user",
            "content": {
                "type": "text",
                "text": format!("Run Batch macro '{key}': {}", serde_json::to_string(steps).unwrap_or_default())
            }
        }]
    }))
}

fn rpc_err(id: Value, code: i64, msg: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}})
}

async fn handle_one(st: &Arc<AppState>, msg: Value, new_session: &mut Option<String>) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(json!({}));
    eprintln!("  rpc {} {}", method, params.get("name").and_then(|n| n.as_str()).unwrap_or(""));
    let Some(id) = id else {
        return None; // notification or response: nothing to send back
    };
    let result = match method {
        "initialize" => {
            let sid = crate::util::rand_token(16);
            if let Ok(mut s) = st.sessions.lock() { if s.len() > 256 { s.clear(); } s.insert(sid.clone()); }
            *new_session = Some(sid);
            init_result(st, params.get("protocolVersion").and_then(|v| v.as_str()))
        }
        "ping" => json!({}),
        "tools/list" => {
            let mut v = match &st.hub {
                Some(h) => crate::hub::tools_list(h),
                None => tools_list().clone(),
            };
            if st.cfg.media_probe {
                if let Some(arr) = v["tools"].as_array_mut() {
                    arr.push(media_probe_tool());
                }
            }
            v
        }
        "tools/call" => {
            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
            let mut args = params.get("arguments").cloned().unwrap_or(json!({}));
            if !args.is_object() {
                args = json!({});
            }
            // optional `computer` argument (hub mode); never passed on to the tool itself
            let computer = args.as_object_mut().and_then(|o| o.remove("computer")).and_then(|c| c.as_str().map(String::from));
            // Enforce hub-level Pause/Stop kill-switch before ANY bridged or forwarded spoke call
            if name != "ReportProblem" && name != "Computers" {
                let cur = st.control.state();
                if cur != crate::control::RunState::Running {
                    let msg = st.control.refusal_message(cur);
                    let tag = if cur == crate::control::RunState::Paused { "paused" } else { "stopped" };
                    st.control.record(&name, crate::util::truncate_chars(&args.to_string(), 180), tag, 0, msg.clone(), true);
                    return Some(json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": msg}], "isError": true}}));
                }
            }
            if let Some(h) = &st.hub {
                if name == "Computers" {
                    return Some(json!({"jsonrpc": "2.0", "id": id, "result": h.computers().await}));
                }
                if let Some(bridged) = h.try_bridge(st, &name, &args).await {
                    let is_err = bridged["isError"] == true;
                    let summary = bridged["content"][0]["text"].as_str().unwrap_or("").to_string();
                    st.control.record(&format!("{name} [bridge]"), crate::util::truncate_chars(&args.to_string(), 180), if is_err { "error" } else { "ok" }, 0, crate::util::truncate_chars(&summary, 180), is_err);
                    return Some(json!({"jsonrpc": "2.0", "id": id, "result": bridged}));
                }
            }
            let known = (st.cfg.media_probe && name == "MediaProbe")
                || tools_list()["tools"].as_array().map(|a| a.iter().any(|t| t["name"] == name.as_str())).unwrap_or(false);
            if !known {
                return Some(rpc_err(id, -32602, &format!("Unknown tool: {name}")));
            }
            match &st.hub {
                None => crate::tools::call(st, &name, args).await,
                Some(h) if name == "ReportProblem" => {
                    // recorded on the hub, tagged with the computer it is about
                    let about = match h.resolve(computer.as_deref()) {
                        Ok(crate::hub::Target::Remote(n)) => n.name,
                        Ok(crate::hub::Target::Local) => h.cfg.name.clone(),
                        Err(_) => computer.clone().unwrap_or_else(|| h.cfg.name.clone()),
                    };
                    crate::tools::call_on(st, &name, args, Some(&about)).await
                }
                Some(h) => match h.resolve(computer.as_deref()) {
                    Err(e) => crate::hub::err_result(&e),
                    Ok(crate::hub::Target::Local) => crate::hub::label_result(crate::tools::call(st, &name, args).await, &h.cfg.name),
                    Ok(crate::hub::Target::Remote(node)) => {
                        let t0 = std::time::Instant::now();
                        let args_sum = crate::util::truncate_chars(&args.to_string(), 180);
                        let r = h.forward(&node, &name, args).await;
                        let is_err = r["isError"] == true;
                        let summary = r["content"][0]["text"].as_str().unwrap_or("");
                        st.control.record(
                            &format!("{name} @{}", node.name),
                            args_sum,
                            if is_err { "error" } else { "ok" },
                            t0.elapsed().as_millis() as u64,
                            crate::util::truncate_chars(summary, 180),
                            is_err,
                        );
                        if is_err && r["content"][0]["text"].as_str().map(|t| !t.starts_with("Error executing")).unwrap_or(true) {
                            r // hub-generated message (offline, key rejected, ...): already names the computer
                        } else {
                            crate::hub::label_result(r, &node.name)
                        }
                    }
                },
            }
        }
        "server/discover" => json!({
            "protocolVersions": SUPPORTED,
            "serverInfo": {"name": "windows-mcp-rs", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {
                "tools": {"listChanged": false},
                "resources": {"subscribe": false, "listChanged": false},
                "prompts": {"listChanged": false},
            },
            "caching": {"ttlMs": 60000}
        }),
        "resources/list" => json!({
            "resources": [
                {
                    "uri": "wmcp://fleet/status",
                    "name": "Fleet Status",
                    "description": "Live cached hub/spoke fleet status, online nodes, versions, and latencies",
                    "mimeType": "application/json"
                },
                {
                    "uri": "wmcp://diagnostics",
                    "name": "Server Diagnostics",
                    "description": "Redacted live health summary (version, uptime, disk space, CDP pool, agent tabs)",
                    "mimeType": "application/json"
                },
                {
                    "uri": "wmcp://site-memory",
                    "name": "Site Memory Keys",
                    "description": "Learned site/app selectors and workflow notes stored in site_memory.json",
                    "mimeType": "application/json"
                }
            ]
        }),
        "resources/read" => {
            let uri = params.get("uri").and_then(|v| v.as_str()).unwrap_or("");
            match read_resource(st, uri) {
                Ok((mime, text)) => json!({"contents": [{"uri": uri, "mimeType": mime, "text": text}]}),
                Err(e) => return Some(rpc_err(id, -32602, &e)),
            }
        }
        "resources/templates/list" => json!({"resourceTemplates": []}),
        "prompts/list" => list_prompts(st),
        "prompts/get" => {
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            match get_prompt(st, name) {
                Ok(v) => v,
                Err(e) => return Some(rpc_err(id, -32602, &e)),
            }
        }
        "logging/setLevel" => json!({}),
        "completion/complete" => json!({"completion": {"values": []}}),
        _ => return Some(rpc_err(id, -32601, &format!("Method not found: {method}"))),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

pub async fn post(State(st): State<Arc<AppState>>, headers: HeaderMap, body: Bytes) -> Response {
    let t0 = std::time::Instant::now();
    if let Some(r) = crate::oauth::check_bearer(&st, &headers) {
        return r;
    }
    let msg: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, axum::Json(rpc_err(Value::Null, -32700, &format!("Parse error: {e}")))).into_response()
        }
    };
    let mut new_session = None;
    let reply = match msg {
        Value::Array(items) if items.len() > 1 => {
            // Concurrent JSON-RPC batch dispatch preserving original order
            let mut set = tokio::task::JoinSet::new();
            for (idx, m) in items.into_iter().enumerate() {
                let st2 = st.clone();
                set.spawn(async move {
                    let mut sid = None;
                    let res = handle_one(&st2, m, &mut sid).await;
                    (idx, res, sid)
                });
            }
            let mut collected: Vec<(usize, Option<Value>)> = Vec::new();
            while let Some(Ok((idx, res, sid))) = set.join_next().await {
                if sid.is_some() && new_session.is_none() {
                    new_session = sid;
                }
                collected.push((idx, res));
            }
            collected.sort_by_key(|(idx, _)| *idx);
            let out: Vec<Value> = collected.into_iter().filter_map(|(_, r)| r).collect();
            if out.is_empty() { None } else { Some(Value::Array(out)) }
        }
        Value::Array(items) => {
            let mut out = Vec::new();
            for m in items {
                if let Some(r) = handle_one(&st, m, &mut new_session).await {
                    out.push(r);
                }
            }
            if out.is_empty() { None } else { Some(Value::Array(out)) }
        }
        m @ Value::Object(_) => handle_one(&st, m, &mut new_session).await,
        _ => Some(rpc_err(Value::Null, -32600, "Invalid Request")),
    };
    let mut resp = match reply {
        None => StatusCode::ACCEPTED.into_response(),
        Some(v) => {
            let body = serde_json::to_vec(&v).unwrap_or_default();
            ([(header::CONTENT_TYPE, "application/json")], body).into_response()
        }
    };
    if let Ok(ms_hdr) = HeaderValue::from_str(&t0.elapsed().as_millis().to_string()) {
        resp.headers_mut().insert("x-wmcp-exec-ms", ms_hdr);
    }
    if let Some(sid) = new_session {
        if let Ok(h) = HeaderValue::from_str(&sid) {
            resp.headers_mut().insert("mcp-session-id", h);
        }
    }
    resp
}

pub async fn get(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(r) = crate::oauth::check_bearer(&st, &headers) {
        return r;
    }
    // No server-initiated stream is offered.
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST, DELETE")]).into_response()
}

pub async fn delete(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(r) = crate::oauth::check_bearer(&st, &headers) {
        return r;
    }
    if let Some(sid) = headers.get("mcp-session-id").and_then(|h| h.to_str().ok()) {
        st.sessions.lock().unwrap().remove(sid);
    }
    StatusCode::OK.into_response()
}
