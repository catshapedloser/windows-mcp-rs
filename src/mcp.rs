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
const SUPPORTED: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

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
            if let Some(h) = &st.hub {
                if name == "Computers" {
                    return Some(json!({"jsonrpc": "2.0", "id": id, "result": h.computers().await}));
                }
                if let Some(bridged) = h.try_bridge(st, &name, &args).await {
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
                        let r = h.forward(&node, &name, args).await;
                        if r["isError"] == true && r["content"][0]["text"].as_str().map(|t| !t.starts_with("Error executing")).unwrap_or(true) {
                            r // hub-generated message (offline, key rejected, ...): already names the computer
                        } else {
                            crate::hub::label_result(r, &node.name)
                        }
                    }
                },
            }
        }
        "resources/list" => json!({"resources": []}),
        "resources/templates/list" => json!({"resourceTemplates": []}),
        "prompts/list" => json!({"prompts": []}),
        "logging/setLevel" => json!({}),
        "completion/complete" => json!({"completion": {"values": []}}),
        _ => return Some(rpc_err(id, -32601, &format!("Method not found: {method}"))),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

pub async fn post(State(st): State<Arc<AppState>>, headers: HeaderMap, body: Bytes) -> Response {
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
