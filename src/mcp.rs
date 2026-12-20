//! MCP Streamable HTTP transport (JSON responses), JSON-RPC dispatch.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock, RwLock};

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::AppState;

/// Exact tools/list result captured from the stock Python windows-mcp (schema parity).
static TOOLS_JSON: &str = include_str!("../baseline/tools_list.json");
static INIT_JSON: &str = include_str!("../baseline/initialize.json");
const SUPPORTED: &[&str] = &["2026-07-28", "2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
static APPLICATION_JSON: HeaderValue = HeaderValue::from_static("application/json");

const TOOL_BUDGET_RULE: &str = "\nTool-budget efficiency: Always fuse multi-step web flows into a single Browser(action=\"burst\") (supports click, fill, select, check, wait_for, form_fill, smart_read in 1 tool call) and never waste a separate scroll call before click (DOM click auto-scrolls below-the-fold elements). Always fuse 2+ desktop/shell/file/multi-Mac actions into a single Batch (up to 128 steps, auto-parallel across Mac mini & MacBook Pro) to avoid hitting per-turn tool-step limits. When waiting for a live web chat or async support reply, NEVER loop Wait + smart_read; call Browser(action=\"wait_for\", text=\"reply\", timeout=120) (optionally scoped to a chat container selector) to block seamlessly in 1 tool call via MutationObserver and immediately get back the new reply text + page digest the moment it arrives. Only during an authorized live support conversation that the user asked you to monitor through resolution, NEVER stop after sending a message to wait for the user to poke you. Chain send + Browser(action=\"wait_for\", text=\"reply\", timeout=120) (in a single burst or immediately after sending), and if a 120s wait times out while the agent is still looking into it, re-call wait_for(text=\"reply\", timeout=120) automatically until the chat resolves or hits a human-only gate (payment/2FA/explicit approval).\n";

/// Adds Anthropic-only `_meta` hints (`anthropic/alwaysLoad` on core desktop tools
/// and `anthropic/maxResultSizeChars` on full-screen readers). Never emits
/// `antigravity/alwaysLoad` and is NEVER applied to non-Claude MCP hosts
/// (Antigravity drops tools carrying `antigravity/alwaysLoad` from its tool list).
pub(crate) fn apply_anthropic_hints(list: &mut Value) {
    let Some(tools) = list.get_mut("tools").and_then(|t| t.as_array_mut()) else {
        return;
    };
    for tool in tools {
        let name = tool["name"].as_str().unwrap_or_default().to_owned();
        if matches!(name.as_str(), "App" | "Snapshot" | "Click" | "Type" | "Shortcut" | "Batch") {
            tool["_meta"]["anthropic/alwaysLoad"] = json!(true);
        }
        if matches!(name.as_str(), "Snapshot" | "Scrape") {
            tool["_meta"]["anthropic/maxResultSizeChars"] = json!(150_000);
        }
    }
}

// Every round trip to the model resends these, so they say each thing once.
// No tool, option or default is dropped.

/// "Or null", and the text spelling of a flag, list or number, go. A choice
/// between two real kinds, such as a window's title or number, stays.
pub(crate) fn lean(schema: &mut Value) {
    match schema {
        Value::Object(map) => {
            if let Some(Value::Array(mut any)) = map.remove("anyOf") {
                let has = |any: &[Value], kind: &str| any.iter().any(|a| a["type"] == kind);
                any.retain(|a| a["type"] != "null");
                if has(&any, "boolean") || has(&any, "array") || has(&any, "number") {
                    any.retain(|a| a["type"] != "string");
                }
                if has(&any, "number") {
                    any.retain(|a| a["type"] != "integer");
                }
                match any.as_mut_slice() {
                    [Value::Object(one)] => map.append(one),
                    _ => {
                        map.insert("anyOf".into(), Value::Array(any));
                    }
                }
            }
            if map.get("default") == Some(&Value::Null) {
                map.remove("default");
            }
            if map.get("additionalProperties") == Some(&Value::Bool(false)) {
                map.remove("additionalProperties");
            }
            map.values_mut().for_each(lean);
        }
        Value::Array(list) => list.iter_mut().for_each(lean),
        _ => {}
    }
}
/// A description without its list of search words, which a model that already
/// has the tool does not need.
fn unlisted(text: &str) -> String {
    let Some(start) = text.find("Keywords: ") else { return text.to_owned() };
    let end = text[start..].find(". ").map_or(text.len(), |at| start + at + 2);
    format!("{}{}", &text[..start], &text[end..])
}

/// Wave 18 description trims (strings only; zero tool or parameter renames).
/// Preserves every flag, default, required array, and safety constraint while
/// cutting repeated boilerplate resent on every MCP round trip.
fn trim_tool_descriptions(tools: &mut [Value]) {
    for tool in tools {
        let name = tool["name"].as_str().unwrap_or_default().to_owned();
        let set_param = |props: &mut Option<&mut serde_json::Map<String, Value>>, key: &str, text: &str| {
            if let Some(p) = props.as_mut().and_then(|m| m.get_mut(key)).and_then(Value::as_object_mut) {
                p.insert("description".into(), Value::String(text.into()));
            }
        };
        let (desc, params): (Option<String>, Vec<(&str, &str)>) = match name.as_str() {
            "Browser" => (
                Some("Background CDP browser automation (no focus steal). Actions: tabs, open, navigate, close, read, click, fill, select, check, upload (resume PDF), wait_for, eval, screenshot, form_inspect, form_fill (Shadow DOM/iframes/ARIA), detect_blockers (never bypass CAPTCHAs), dismiss_blockers, configure_autonomy. Prefer form_fill/fill over clipboard shortcuts.".into()),
                vec![
                    ("action", "tabs|open|navigate|close|read|form_inspect|form_fill|click|fill|select|check|upload|wait_for|eval|screenshot|detect_blockers|dismiss_blockers|configure_autonomy"),
                    ("fields", "form_fill map {label_or_selector: value} with read-back check."),
                    ("accept_confirm", "configure_autonomy: allow confirm() OK (default false)."),
                    ("tab", "Tab index, id, title, or URL substring (default: first tab)."),
                ],
            ),
            "Batch" => (
                Some("Multi-step plan in one call with verify_contains/verify_not_contains. Pass task_id to checkpoint (resume=true continues); idempotency_key skips duplicates; parallel=true runs independent steps concurrently. Supports {{profile.<field>}} (SiteMemory). Avoid clipboard shortcuts. action='annotate' draws over screen; 'annotate_clear' erases.".into()),
                vec![
                    ("steps", "{tool, args, verify_contains?, verify_not_contains?, wait_ms?, on_error?, idempotency_key?}[] (max 40)."),
                    ("task_id", "Checkpoint id (SiteMemory ledger)."),
                    ("resume", "Skip completed task_id steps (default false)."),
                    ("profile", "Profile for {{profile.<field>}} (default 'default')."),
                    ("on_error", "'stop' (default) or 'continue'."),
                    ("parallel", "Run independent steps concurrently (default false)."),
                    ("action", "annotate or annotate_clear."),
                    ("shapes", "annotate shapes: {kind: draw|circle|rect|arrow|text|callout, target_ref?:'#N'|name, x?, y?, x2?, y2?, radius?, w?, h?, label?, strokes?:[{d,color,width,fill}], tag?, size?:small|medium|large|full, ttl_ms?}. No x/y/target_ref places text/callout at pointer."),
                    ("tag", "annotate_clear: erase only this tag."),
                    ("ttl_ms", "annotate duration ms (shape ttl_ms wins; 0 keeps until annotate_clear or Stop; defaults: read-time/5000/600000)."),
                    ("see", "Return small post-action crop (drawings default true)."),
                ],
            ),
            "Snapshot" => {
                let mac_note = if cfg!(target_os = "macos") {
                    " macOS AX tree, screen points. Background windows fold; window_handle= or find= expands."
                } else {
                    ""
                };
                (
                    Some(format!("Inspect desktop windows, interactive elements, and scroll areas. Flags: use_vision, use_annotation (default true), use_ui_tree (default true), width/height_reference_lines (grid, needs vision), use_dom (browser), display=[0], full_values=true, find=\"a, b\". Call first before acting.{mac_note}")),
                    vec![
                        ("diff", "Unset: delta if recent, else full. false: always full."),
                        ("full_values", "Untruncated escaped field values (default false)."),
                        ("find", "Filter UI tree lines by comma-separated words (ignores diff)."),
                    ],
                )
            }
            "Screenshot" => {
                let extra = if cfg!(target_os = "macos") {
                    " action='replay' returns frames since last action."
                } else {
                    " action='replay' returns recent frames; 'watch' waits seconds first."
                };
                (
                    Some(format!("Fast screenshot-first snapshot (skips UI tree); use Snapshot for element ids/DOM. If downscaled, multiply image coords by original/displayed ratio.{extra}")),
                    vec![("pilot_marks", "Include Pilot pill/bubbles/countdown (default false).")],
                )
            }
            "FileSystem" => (
                Some("File ops. Modes: read (offset/limit), write (append=true), copy, move, delete (recursive=true), list (pattern), search (glob), info. Relative paths resolve from Desktop; use absolute paths elsewhere.".into()),
                vec![],
            ),
            "App" => {
                let mac_note = if cfg!(target_os = "macos") {
                    " macOS: /Applications, AX resize/switch."
                } else {
                    ""
                };
                (
                    Some(format!("Apps/windows. Modes: launch (name), launch_executable (path+argv/cwd), resize, switch.{mac_note}")),
                    vec![
                        ("then_say", "One-line reply when expect holds; ends turn."),
                        ("expect_within", "Wait seconds for expect (default 3, max 120)."),
                        ("expect", "Text expected visible after action."),
                    ],
                )
            }
            "Type" => {
                let mac_note = if cfg!(target_os = "macos") {
                    " Dropdown picks option; checkbox/switch/radio accepts on|off."
                } else {
                    ""
                };
                (
                    Some(format!("Type at loc or label with readback. clear=true replaces; press_enter=true submits; caret_position='start'|'end'|'idle'.{mac_note}")),
                    vec![],
                )
            }
            _ => (None, vec![]),
        };
        if let Some(d) = desc {
            tool["description"] = Value::String(d);
        }
        if !params.is_empty() {
            let mut props = tool.pointer_mut("/inputSchema/properties").and_then(Value::as_object_mut);
            for (k, v) in params {
                set_param(&mut props, k, v);
            }
        }
    }
}

/// The list as every client is sent it: every tool and option, said once.
fn lean_list(tools: &mut [Value]) {
    trim_tool_descriptions(tools);
    for tool in tools {
        if let Some(schema) = tool.get_mut("inputSchema") {
            lean(schema);
        }
        if let Some(said) = tool["description"].as_str().map(unlisted) {
            tool["description"] = Value::String(said);
        }
        let name = tool["name"].clone();
        for at in ["", "/annotations"] {
            if let Some(map) = tool.pointer_mut(at).and_then(Value::as_object_mut) {
                if map.get("title") == Some(&name) {
                    map.remove("title");
                }
            }
        }
    }
}

pub fn tools_list() -> &'static Value {
    static T: OnceLock<Value> = OnceLock::new();
    T.get_or_init(|| {
        let mut v = assembled_list();
        if let Some(t) = v.get_mut("tools").and_then(|t| t.as_array_mut()) {
            lean_list(t);
        }
        v
    })
}

/// The list with this machine's additions, before it is slimmed for sending.
fn assembled_list() -> Value {
    #[allow(unused_mut)]
    let mut v: Value = serde_json::from_str(TOOLS_JSON).expect("tools_list.json");
    if let Some(t) = v.get_mut("tools").and_then(|t| t.as_array_mut()) {
        crate::tools::patch_tool_list(t);
        t.push(crate::tools::report_problem_tool());
    }
    #[cfg(target_os = "macos")]
    crate::mac::patch_tool_descriptions(&mut v);
    v
}

fn known_tool_names() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        tools_list()["tools"]
            .as_array()
            .map(|a| a.iter().filter_map(|t| t["name"].as_str()).collect())
            .unwrap_or_default()
    })
}

fn wraps_result_names() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        tools_list()["tools"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|t| t.get("outputSchema").is_some())
                    .filter_map(|t| t["name"].as_str())
                    .collect()
            })
            .unwrap_or_default()
    })
}

/// Tools whose schema has an outputSchema (FastMCP wraps their result as {"result": ...}).
pub fn wraps_result(name: &str) -> bool {
    wraps_result_names().contains(name)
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

struct HubToolsCacheEntry {
    names: String,
    media_probe: bool,
    anthropic: bool,
    bytes: Bytes,
}

/// Pre-serialized `tools/list` result JSON bytes cached via `OnceLock` per spoke/hub mode
/// (default non-Claude MCP host view: zero `alwaysLoad` `_meta` keys).
pub fn cached_tools_list_bytes(hub: Option<&crate::hub::Hub>, media_probe: bool) -> Bytes {
    cached_tools_list_bytes_for_client(hub, media_probe, false)
}

/// Pre-serialized `tools/list` result JSON bytes keyed by spoke/hub mode and client family.
/// Returns an O(1) refcount-cloned `Bytes` slice with zero `Value` tree rebuilding on hot hits.
pub fn cached_tools_list_bytes_for_client(
    hub: Option<&crate::hub::Hub>,
    media_probe: bool,
    anthropic: bool,
) -> Bytes {
    match hub {
        None if !media_probe && !anthropic => {
            static SPOKE_BYTES: OnceLock<Bytes> = OnceLock::new();
            SPOKE_BYTES
                .get_or_init(|| Bytes::from(serde_json::to_vec(tools_list()).expect("serialize spoke tools_list")))
                .clone()
        }
        None if !media_probe && anthropic => {
            static SPOKE_ANTHROPIC_BYTES: OnceLock<Bytes> = OnceLock::new();
            SPOKE_ANTHROPIC_BYTES
                .get_or_init(|| {
                    let mut v = tools_list().clone();
                    apply_anthropic_hints(&mut v);
                    Bytes::from(serde_json::to_vec(&v).expect("serialize spoke anthropic tools_list"))
                })
                .clone()
        }
        None => {
            static SPOKE_PROBE_CACHE: OnceLock<RwLock<Option<(bool, Bytes)>>> = OnceLock::new();
            let lock = SPOKE_PROBE_CACHE.get_or_init(|| RwLock::new(None));
            if let Ok(guard) = lock.read() {
                if let Some((a, ref b)) = *guard {
                    if a == anthropic {
                        return b.clone();
                    }
                }
            }
            let mut v = tools_list().clone();
            if anthropic {
                apply_anthropic_hints(&mut v);
            }
            if let Some(arr) = v["tools"].as_array_mut() {
                arr.push(media_probe_tool());
            }
            let bytes = Bytes::from(serde_json::to_vec(&v).expect("serialize spoke tools_list+probe"));
            if let Ok(mut guard) = lock.write() {
                *guard = Some((anthropic, bytes.clone()));
            }
            bytes
        }
        Some(h) => {
            static HUB_CACHE: OnceLock<RwLock<Option<HubToolsCacheEntry>>> = OnceLock::new();
            let lock = HUB_CACHE.get_or_init(|| RwLock::new(None));
            let names = h.names_for_description();
            if let Ok(guard) = lock.read() {
                if let Some(entry) = guard.as_ref() {
                    if entry.media_probe == media_probe
                        && entry.anthropic == anthropic
                        && entry.names == names
                    {
                        return entry.bytes.clone();
                    }
                }
            }
            let mut v = crate::hub::tools_list(h);
            if anthropic {
                apply_anthropic_hints(&mut v);
            }
            if media_probe {
                if let Some(arr) = v["tools"].as_array_mut() {
                    arr.push(media_probe_tool());
                }
            }
            let bytes = Bytes::from(serde_json::to_vec(&v).expect("serialize hub tools_list"));
            if let Ok(mut guard) = lock.write() {
                *guard = Some(HubToolsCacheEntry {
                    names,
                    media_probe,
                    anthropic,
                    bytes: bytes.clone(),
                });
            }
            bytes
        }
    }
}

fn init_base() -> &'static Value {
    static BASE: OnceLock<Value> = OnceLock::new();
    BASE.get_or_init(|| serde_json::from_str(INIT_JSON).expect("initialize.json"))
}

const PILOT_GUIDE:&str=include_str!("../docs/Pilot-Agent.md");
const PILOT_HINT:&str="\nCircuitPaw Pilot. Read pilot://guide for live steering, verified forms and tracked walkthroughs. Just act: a locked or sleeping desktop refuses input and says so, and WaitFor(condition=\"pilot_status\") explains why. If asked to listen use WaitFor(condition=\"pilot_stream\",timeout=30) on one connection. Use background actions, verify the actual outcome and respect explicit stops. Never queue desktop input for a locked Mac. The user must authorize consequential actions. A screen action's result ends with a Now section showing what changed, with fresh ids: act on it and skip the Snapshot. On the finishing Click, Type, Shortcut, Scroll, App or Batch call pass expect (text that will be on screen if it worked).\n";
const PILOT_PROMPTS:[(&str,&str,&str);3]=[
    ("pilot:listen","Listen for directions while working","Read pilot://guide and start a Pilot voice session on this computer using WaitFor with condition pilot_stream and timeout 30. Follow corrections in order. Do only the work I request. Keep consequential steps on hold until I authorize them. Release the stream when we finish."),
    ("pilot:walkthrough","Show me each step in the active task","Read pilot://guide and walk me through the selected window. Use the current window handle and one numbered, tracked annotation at a time. Pause for my next direction. Never click or type for me during a walkthrough unless I ask."),
    ("pilot:background","Continue the task without moving my pointer","Read pilot://guide and check pilot_status on my chosen computer. Do independent background work first. Keep the pointer, keyboard and clipboard free. Do not manipulate a locked desktop. Check the result and tell me exactly what still needs my attention.")
];
fn build_instructions(hub: Option<&crate::hub::Hub>) -> String {
    #[cfg(target_os = "macos")]
    let base_instr = "\nThis MCP server controls a macOS desktop (the tool names follow windows-mcp): Snapshot lists the\nAccessibility tree with [id:N] labels, Click/Type/Scroll act on them, PowerShell runs shell commands.\n";
    #[cfg(not(target_os = "macos"))]
    let base_instr = init_base()["instructions"].as_str().unwrap_or("");
    const TEXT_EDIT_RULE: &str = "Text & clipboard efficiency: Use Type(clear=true) to replace text (never cmd/ctrl+A first), Snapshot(full_values=true) or Scrape to read text, and Browser(form_fill/fill) on web pages instead of select-all/copy/paste/cut shortcuts.\n";
    match hub {
        Some(h) => format!("{base_instr}{PILOT_HINT}{TOOL_BUDGET_RULE}{TEXT_EDIT_RULE}{}", crate::hub::instructions(h)),
        None => format!("{base_instr}{PILOT_HINT}{TOOL_BUDGET_RULE}{TEXT_EDIT_RULE}"),
    }
}

fn init_result(hub: Option<&crate::hub::Hub>, client_version: Option<&str>) -> Value {
    let base = init_base();
    let pv = client_version.filter(|v| SUPPORTED.contains(v)).unwrap_or("2025-06-18");
    let instructions = build_instructions(hub);
    json!({
        "protocolVersion": pv,
        "capabilities": base["capabilities"],
        "serverInfo": base["serverInfo"],
        "instructions": instructions,
    })
}

fn read_resource(st: &AppState, uri: &str) -> Result<(&'static str, String), String> {
    match uri {
        "pilot://guide" => Ok(("text/markdown",PILOT_GUIDE.to_string())),
        "pilot://availability" => Ok(("application/json",crate::pilot::availability::status(crate::pilot::availability::current()).to_string())),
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
            let map = crate::agent::load_memory_arc(&st.cfg.dir);
            let txt = if map.is_empty() {
                "{}".into()
            } else {
                serde_json::to_string_pretty(map.as_ref()).unwrap_or_else(|_| "{}".into())
            };
            Ok(("application/json", txt))
        }
        _ => Err(format!("Unknown resource URI: {uri}")),
    }
}

fn list_prompts(st: &AppState) -> Value {
    let map = crate::agent::load_macros_arc(&st.cfg.dir);
    let mut prompts: Vec<Value> = map
        .iter()
        .map(|(k, steps)| {
            json!({
                "name": format!("macro:{k}"),
                "description": format!("Saved Batch macro '{k}' ({} steps)", steps.len()),
                "arguments": []
            })
        })
        .collect();
    prompts.extend(PILOT_PROMPTS.iter().map(|(name,description,_)|json!({"name":name,"description":description,"arguments":[]})));
    json!({"prompts": prompts})
}

fn get_prompt(st: &AppState, name: &str) -> Result<Value, String> {
    if let Some((_,description,text))=PILOT_PROMPTS.iter().find(|(key,_,_)|name==*key){
        return Ok(json!({"description":description,"messages":[{"role":"user","content":{"type":"text","text":text}}]}))
    }
    let key = name.strip_prefix("macro:").unwrap_or(name);
    let map = crate::agent::load_macros_arc(&st.cfg.dir);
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

/// `computer: "iphone"`: the phone paired to this Mac, so only a Mac has it.
#[cfg(target_os = "macos")]
fn on_phone(computer: Option<&str>) -> bool {
    computer.is_some_and(crate::ios::is_phone)
}

#[cfg(not(target_os = "macos"))]
fn on_phone(_: Option<&str>) -> bool {
    false
}

/// The first name in a call that means a computer other than this one or its
/// phone, at any depth.
fn names_another<'a>(args: &'a Value, mine: &dyn Fn(&str) -> bool) -> Option<&'a str> {
    let other = |v: &'a Value| -> Option<&'a str> { v.as_str().filter(|name| !on_phone(Some(name)) && !mine(name)) };
    let fleet = match &args["computers"] {
        Value::Array(names) => names.iter().find_map(other),
        one => other(one),
    };
    fleet.or_else(|| {
        args["steps"].as_array()?.iter().find_map(|step| {
            other(&step["computer"]).or_else(|| other(&step["args"]["computer"])).or_else(|| names_another(&step["args"], mine))
        })
    })
}

fn rpc_err(id: Value, code: i64, msg: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}})
}

#[inline]
fn wrap_raw_rpc_result(id: &Value, result_bytes: &[u8]) -> Bytes {
    let mut buf = Vec::with_capacity(36 + result_bytes.len());
    buf.extend_from_slice(br#"{"jsonrpc":"2.0","id":"#);
    let _ = serde_json::to_writer(&mut buf, id);
    buf.extend_from_slice(br#","result":"#);
    buf.extend_from_slice(result_bytes);
    buf.push(b'}');
    Bytes::from(buf)
}

#[inline]
fn serialize_json_bytes(v: &Value) -> Bytes {
    let mut buf = Vec::with_capacity(256);
    let _ = serde_json::to_writer(&mut buf, v);
    Bytes::from(buf)
}

#[inline]
fn json_bytes_response(status: StatusCode, body: Bytes) -> Response {
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = status;
    resp.headers_mut().insert(header::CONTENT_TYPE, APPLICATION_JSON.clone());
    resp
}

#[inline]
fn ms_header(ms: u128) -> HeaderValue {
    match ms {
        0 => HeaderValue::from_static("0"),
        1 => HeaderValue::from_static("1"),
        2 => HeaderValue::from_static("2"),
        3 => HeaderValue::from_static("3"),
        4 => HeaderValue::from_static("4"),
        5 => HeaderValue::from_static("5"),
        6 => HeaderValue::from_static("6"),
        7 => HeaderValue::from_static("7"),
        8 => HeaderValue::from_static("8"),
        9 => HeaderValue::from_static("9"),
        n => HeaderValue::from_str(&n.to_string()).unwrap_or_else(|_| HeaderValue::from_static("0")),
    }
}

pub(crate) async fn handle_one(st: &Arc<AppState>, msg: Value, new_session: &mut Option<String>) -> Option<Value> {
    handle_session(st,msg,new_session,false).await
}

pub(crate) async fn handle_session(st:&Arc<AppState>,msg:Value,new_session:&mut Option<String>,local:bool)->Option<Value>{
    let hub=if local {None}else{st.hub.as_ref()};
    let mut obj = match msg {
        Value::Object(m) => m,
        _ => return Some(rpc_err(Value::Null, -32600, "Invalid Request")),
    };
    let id = obj.remove("id");
    let method_val = obj.remove("method");
    let method = method_val.as_ref().and_then(|m| m.as_str()).unwrap_or("");
    let params = obj.remove("params").unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    eprintln!("  rpc {} {}", method, params.get("name").and_then(|n| n.as_str()).unwrap_or(""));
    let Some(id) = id else {
        return None; // notification or response: nothing to send back
    };
    let result = match method {
        "initialize" => {
            let sid = crate::util::rand_token(16);
            let client = crate::client::current().unwrap_or_else(crate::client::Client::fresh);
            if let Some(cname) = params
                .get("clientInfo")
                .and_then(|ci| ci.get("name"))
                .and_then(|v| v.as_str())
            {
                if crate::client::is_anthropic_client_name(cname) {
                    client
                        .anthropic_client
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            st.sessions.register(sid.clone(), client);
            *new_session = Some(sid);
            init_result(hub.map(Arc::as_ref), params.get("protocolVersion").and_then(|v| v.as_str()))
        }
        "ping" => json!({}),
        "tools/list" => {
            let mut v = match hub {
                Some(h) => crate::hub::tools_list(h),
                None => tools_list().clone(),
            };
            if crate::client::is_anthropic_client() {
                apply_anthropic_hints(&mut v);
            }
            if st.cfg.media_probe {
                if let Some(arr) = v["tools"].as_array_mut() {
                    arr.push(media_probe_tool());
                }
            }
            v
        }
        "tools/call" => {
            let mut pmap = match params {
                Value::Object(m) => m,
                _ => serde_json::Map::new(),
            };
            let name = match pmap.remove("name") {
                Some(Value::String(s)) => s,
                _ => String::new(),
            };
            let mut args = match pmap.remove("arguments") {
                Some(v @ Value::Object(_)) => v,
                _ => Value::Object(serde_json::Map::new()),
            };
            // optional `computer` argument (hub mode); never passed on to the tool itself
            let computer = args
                .as_object_mut()
                .and_then(|o| o.remove("computer"))
                .and_then(|c| match c {
                    Value::String(s) => Some(s),
                    _ => None,
                });
            if local && !on_phone(computer.as_deref()) && computer.as_deref().is_some_and(|name|name!="local"){
                return Some(json!({"jsonrpc":"2.0","id":id,"result":crate::hub::err_result("This client is local. Use the fleet connection for remote work.")}));
            }
            // A server with nowhere to forward (no hub, or a linked caller) runs only what
            // is meant for this computer. Dropping the name instead would run it here.
            if crate::client::reach(st).is_none() && !matches!(name.as_str(), "Computers" | "ReportProblem") {
                let named = computer.is_some() || args.get("computers").is_some() || args.get("steps").is_some();
                if let Some((me, other)) = named.then(|| {
                    let (me, aliases) = crate::hub::own_name(st);
                    let mine = |q: &str| crate::hub::names(q, &me, &aliases);
                    let other = computer.as_deref().filter(|q| !on_phone(Some(q)) && !mine(q)).or_else(|| names_another(&args, &mine)).map(str::to_string);
                    other.map(|other| (me.clone(), other))
                }).flatten() {
                    let why = format!("This connection only controls {me}, and the call names \"{other}\". Nothing ran. Connect to the hub to reach other computers.");
                    return Some(json!({"jsonrpc":"2.0","id":id,"result":crate::hub::err_result(&why)}));
                }
            }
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
            // This computer is in the chain whether it runs the call, forwards it or drives the phone.
            let _working = crate::awake::working();
            // The iPhone paired to this Mac. After the Stop check above, and for known tools only.
            #[cfg(target_os = "macos")]
            let phone_steps = name == "Batch" && args["steps"].as_array().is_some_and(|steps| steps.iter().any(|s| on_phone(s["args"]["computer"].as_str())));
            // A Batch carries the outer `computer` with it, so its steps are never guessed about.
            #[cfg(target_os = "macos")]
            if let (true, Some(outer), Some(map)) = (name == "Batch", computer.as_deref(), args.as_object_mut()) {
                map.insert("computer".into(), json!(outer));
            }
            #[cfg(target_os = "macos")]
            if (on_phone(computer.as_deref()) || phone_steps) && name != "ReportProblem" && name != "Computers" && known_tool_names().contains(name.as_str()) {
                let began = std::time::Instant::now();
                let said = crate::util::truncate_chars(&args.to_string(), 180);
                let result = crate::ios::call(&name, args, || st.control.state() != crate::control::RunState::Running || crate::interrupt::global().is_aborted()).await;
                let failed = result["isError"] == true;
                let summary = crate::util::truncate_chars(result["content"][0]["text"].as_str().unwrap_or(""), 180);
                st.control.record(&format!("{name} [iphone]"), said, if failed { "error" } else { "ok" }, began.elapsed().as_millis() as _, summary, failed);
                return Some(json!({"jsonrpc": "2.0", "id": id, "result": result}));
            }
            if let Some(h) = hub {
                if name == "Computers" {
                    return Some(json!({"jsonrpc": "2.0", "id": id, "result": h.computers().await}));
                }
                if let Some(bridged) = h.try_bridge(st, &name, &args).await {
                    let is_err = bridged["isError"] == true;
                    let summary = bridged["content"][0]["text"].as_str().unwrap_or("");
                    st.control.record(&format!("{name} [bridge]"), crate::util::truncate_chars(&args.to_string(), 180), if is_err { "error" } else { "ok" }, 0, crate::util::truncate_chars(summary, 180), is_err);
                    return Some(json!({"jsonrpc": "2.0", "id": id, "result": bridged}));
                }
            }
            let known = (st.cfg.media_probe && name == "MediaProbe") || known_tool_names().contains(name.as_str());
            if !known {
                return Some(rpc_err(id, -32602, &format!("Unknown tool: {name}")));
            }
            crate::tools::plain_look(&name, &mut args);
            match hub {
                None => crate::tools::call(st, &name, args).await,
                Some(h) if name == "ReportProblem" => {
                    // recorded on the hub, tagged with the computer it is about
                    let about = match h.resolve(computer.as_deref()) {
                        Ok(crate::hub::Target::Remote(n)) => n.name,
                        Ok(crate::hub::Target::Local) => h.cfg.name.clone(),
                        Err(_) => computer.unwrap_or_else(|| h.cfg.name.clone()),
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
                {"uri":"pilot://guide","name":"Pilot agent guide","description":"Voice, background work, forms and walkthroughs","mimeType":"text/markdown"},
                {"uri":"pilot://availability","name":"This computer","description":"Live desktop availability and background capabilities","mimeType":"application/json"},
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
            let bytes = serialize_json_bytes(&rpc_err(Value::Null, -32700, &format!("Parse error: {e}")));
            return json_bytes_response(StatusCode::BAD_REQUEST, bytes);
        }
    };
    // Zero-alloc hot path for single `tools/list` and `ping` requests (no Value tree rebuild/clone).
    if let Value::Object(ref obj) = msg {
        match obj.get("method").and_then(|m| m.as_str()) {
            Some("tools/list") => {
                eprintln!("  rpc tools/list ");
                let is_anthropic = headers
                    .get("mcp-session-id")
                    .and_then(|h| h.to_str().ok())
                    .and_then(|sid| st.sessions.lookup(sid, false))
                    .is_some_and(|c| c.anthropic_client.load(std::sync::atomic::Ordering::Relaxed))
                    || headers
                        .get(header::USER_AGENT)
                        .and_then(|h| h.to_str().ok())
                        .is_some_and(crate::client::is_anthropic_client_name);
                let mut resp = match obj.get("id") {
                    None => StatusCode::ACCEPTED.into_response(),
                    Some(id) => {
                        let cached = cached_tools_list_bytes_for_client(
                            st.hub.as_deref(),
                            st.cfg.media_probe,
                            is_anthropic,
                        );
                        json_bytes_response(StatusCode::OK, wrap_raw_rpc_result(id, &cached))
                    }
                };
                resp.headers_mut().insert("x-wmcp-exec-ms", ms_header(t0.elapsed().as_millis()));
                return resp;
            }
            Some("ping") => {
                eprintln!("  rpc ping ");
                let mut resp = match obj.get("id") {
                    None => StatusCode::ACCEPTED.into_response(),
                    Some(id) => json_bytes_response(StatusCode::OK, wrap_raw_rpc_result(id, b"{}")),
                };
                resp.headers_mut().insert("x-wmcp-exec-ms", ms_header(t0.elapsed().as_millis()));
                return resp;
            }
            _ => {}
        }
    }
    let owner=if let Some(sid)=headers.get("mcp-session-id").and_then(|h|h.to_str().ok()){
        if sid.len()>64 || !sid.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-'||b==b'_'){
            return StatusCode::NOT_FOUND.into_response()
        }
        let Some(c)=st.sessions.lookup(sid,false) else{return StatusCode::NOT_FOUND.into_response()};
        c
    }else if msg["method"]=="initialize" {
        crate::client::Client::fresh()
    }else{
        // Stateless HTTP clients share a scope only within their credential.
        let key=headers.get("authorization").and_then(|v|v.to_str().ok()).unwrap_or("");
        let name=format!("stateless:{}",crate::util::sha256_b64url(key.as_bytes()));
        st.sessions.lookup(&name,true).unwrap()
    };
    let mut new_session = None;
    let reply = crate::client::CURRENT.scope(owner,async { match msg {
        Value::Array(items) if items.len() > 1 => {
            // Concurrent JSON-RPC batch dispatch preserving original order
            let mut set = tokio::task::JoinSet::new();
            for (idx, m) in items.into_iter().enumerate() {
                let st2 = st.clone();
                crate::client::spawn(&mut set,async move {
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
    }}).await;
    let mut resp = match reply {
        None => StatusCode::ACCEPTED.into_response(),
        Some(v) => json_bytes_response(StatusCode::OK, serialize_json_bytes(&v)),
    };
    resp.headers_mut().insert("x-wmcp-exec-ms", ms_header(t0.elapsed().as_millis()));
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
        st.sessions.remove(sid);
    }
    StatusCode::OK.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_core_tools_never_emit_antigravity_always_load_and_gate_anthropic_hints() {
        // Default (Antigravity / non-Claude) tools/list: ZERO antigravity/alwaysLoad
        // and ZERO alwaysLoad keys anywhere across all 25 tools.
        let default_tools = tools_list()["tools"].as_array().unwrap();
        assert_eq!(default_tools.len(), 25);
        for t in default_tools {
            let meta = &t["_meta"];
            assert!(
                meta.get("antigravity/alwaysLoad").is_none(),
                "antigravity/alwaysLoad must never be emitted (found on {})",
                t["name"]
            );
            assert!(
                meta.get("anthropic/alwaysLoad").is_none(),
                "default tools_list must not emit anthropic/alwaysLoad (found on {})",
                t["name"]
            );
        }
        let raw_default = String::from_utf8(cached_tools_list_bytes(None, false).to_vec()).unwrap();
        assert!(!raw_default.contains("alwaysLoad"), "default bytes must contain zero alwaysLoad keys");

        // Claude / Anthropic client view keeps anthropic/alwaysLoad on the 6 core tools
        // and STILL never emits antigravity/alwaysLoad.
        let anthropic_bytes = cached_tools_list_bytes_for_client(None, false, true);
        let parsed: Value = serde_json::from_slice(&anthropic_bytes).unwrap();
        let anthropic_tools = parsed["tools"].as_array().unwrap();
        let ready: Vec<&str> = anthropic_tools
            .iter()
            .filter(|t| t["_meta"]["anthropic/alwaysLoad"] == true)
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(ready.len(), 6, "{ready:?}");
        assert!(ready.contains(&"Batch"));
        assert!(anthropic_tools
            .iter()
            .all(|t| t["_meta"].get("antigravity/alwaysLoad").is_none()));

        assert!(crate::client::is_anthropic_client_name("claude-code"));
        assert!(crate::client::is_anthropic_client_name("Claude Desktop"));
        assert!(crate::client::is_anthropic_client_name("Anthropic-MCP"));
        assert!(!crate::client::is_anthropic_client_name("antigravity"));
        assert!(!crate::client::is_anthropic_client_name("gemini-cli"));
    }

    #[test]
    fn test_cached_tools_list_spoke_byte_for_byte_parity_25_tools() {
        let expected = serde_json::to_vec(tools_list()).expect("expected spoke json");
        let cached1 = cached_tools_list_bytes(None, false);
        let cached2 = cached_tools_list_bytes(None, false);
        assert_eq!(cached1.as_ref(), expected.as_slice());
        assert_eq!(cached2.as_ref(), expected.as_slice());
        // Zero-copy Bytes clone shares the exact same backing allocation
        assert_eq!(cached1.as_ptr(), cached2.as_ptr());

        let parsed: Value = serde_json::from_slice(&cached1).expect("valid json");
        let tools = parsed["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 25, "spoke mode must expose exact 25-tool frozen schema");
    }

    #[test]
    fn test_cached_tools_list_hub_byte_for_byte_parity_26_tools() {
        let tmp_nodes = std::env::temp_dir().join(format!("mcp-tools-cache-test-{}.json", std::process::id()));
        let _ = std::fs::write(
            &tmp_nodes,
            r#"{"nodes":[{"name":"MacBook Pro","aliases":["macbook"],"os":"macOS","url":"http://127.0.0.1:9","api_key":"k","added":"2026-12-13","version":"0.23.0"}],"removed":[]}"#,
        );
        let hub = crate::hub::Hub::new(crate::hub::HubCfg {
            name: "Mac mini".into(),
            aliases: vec!["mini".into()],
            default_computer: None,
            join_token: None,
            nodes_file: tmp_nodes.clone(),
            health_interval: 30,
            call_timeout: 30,
        });

        let expected = serde_json::to_vec(&crate::hub::tools_list(&hub)).expect("expected hub json");
        let cached1 = cached_tools_list_bytes(Some(&hub), false);
        let cached2 = cached_tools_list_bytes(Some(&hub), false);
        assert_eq!(cached1.as_ref(), expected.as_slice());
        assert_eq!(cached2.as_ref(), expected.as_slice());
        assert_eq!(cached1.as_ptr(), cached2.as_ptr());

        let parsed: Value = serde_json::from_slice(&cached1).expect("valid json");
        let tools = parsed["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 26, "hub mode must expose exact 26-tool frozen schema");
        assert!(tools.iter().any(|t| t["name"] == "Computers"));

        let _ = std::fs::remove_file(&tmp_nodes);
    }

    #[test]
    fn test_wrap_raw_rpc_result_parity_and_fast_dispatch() {
        let cached = cached_tools_list_bytes(None, false);
        for id in [json!(1), json!("req-42"), json!(999999)] {
            let raw = wrap_raw_rpc_result(&id, &cached);
            let parsed: Value = serde_json::from_slice(&raw).expect("valid rpc envelope");
            assert_eq!(parsed["jsonrpc"], "2.0");
            assert_eq!(parsed["id"], id);
            assert_eq!(&parsed["result"], tools_list());
        }

        let t0 = std::time::Instant::now();
        for i in 0..100u64 {
            let b = wrap_raw_rpc_result(&json!(i), &cached);
            assert!(b.len() > cached.len());
        }
        let elapsed_us = t0.elapsed().as_micros();
        assert!(u128::from(elapsed_us) < crate::util::time_limit(50_000), "100x cached tools/list wrap should be fast, took {elapsed_us}us");
    }

    #[test]
    fn test_wraps_result_and_known_tools_o1_parity() {
        let arr = tools_list()["tools"].as_array().expect("tools");
        for t in arr {
            let name = t["name"].as_str().expect("tool name");
            assert!(known_tool_names().contains(name));
            assert_eq!(wraps_result(name), t.get("outputSchema").is_some());
        }
        assert!(!known_tool_names().contains("NonExistentToolXYZ"));
        assert!(!wraps_result("NonExistentToolXYZ"));
    }

    #[test]
    fn test_init_instructions_include_tool_budget_rule() {
        let instr = build_instructions(None);
        assert!(instr.contains("pilot://guide"));
        assert!(instr.contains("pilot_stream"));
        assert!(instr.contains(r#"Browser(action="burst")"#));
        assert!(instr.contains("never waste a separate scroll call before click"));
        assert!(instr.contains("Batch (up to 128 steps"));
        assert!(instr.contains(r#"Browser(action="wait_for", text="reply", timeout=120)"#));
        assert!(instr.contains("MutationObserver"));
        assert!(instr.contains("NEVER stop after sending a message to wait for the user to poke you"));
        assert!(instr.contains("human-only gate (payment/2FA/explicit approval)"));
    }

    #[test]
    fn test_all_spoke_and_hub_tools_have_explicit_safe_annotations() {
        let spoke_tools = tools_list()["tools"].as_array().expect("spoke tools");
        assert_eq!(spoke_tools.len(), 25, "spoke must stay frozen at 25 tools");

        let tmp_nodes = std::env::temp_dir().join(format!("mcp-ann-test-{}.json", std::process::id()));
        let _ = std::fs::write(
            &tmp_nodes,
            r#"{"nodes":[{"name":"MacBook Pro","aliases":["macbook"],"os":"macOS","url":"http://127.0.0.1:9","api_key":"k","added":"2026-12-14","version":"0.24.1"}],"removed":[]}"#,
        );
        let hub = crate::hub::Hub::new(crate::hub::HubCfg {
            name: "Mac mini".into(),
            aliases: vec!["mini".into()],
            default_computer: None,
            join_token: None,
            nodes_file: tmp_nodes.clone(),
            health_interval: 30,
            call_timeout: 30,
        });
        let hub_list = crate::hub::tools_list(&hub);
        let hub_tools = hub_list["tools"].as_array().expect("hub tools");
        assert_eq!(hub_tools.len(), 26, "hub must stay frozen at 26 tools");

        for (mode, list) in [("spoke", spoke_tools), ("hub", hub_tools)] {
            for t in list {
                let name = t["name"].as_str().expect("tool name");
                let ann = t.get("annotations")
                    .and_then(|a| a.as_object())
                    .unwrap_or_else(|| panic!("{mode} tool {name} missing explicit annotations"));
                for key in ["readOnlyHint", "destructiveHint", "idempotentHint", "openWorldHint"] {
                    assert!(
                        ann.get(key).and_then(|v| v.as_bool()).is_some(),
                        "{mode} tool {name} missing boolean annotation {key}"
                    );
                }
                if matches!(name, "Browser" | "Batch" | "SiteMemory" | "App" | "Notification" | "Move" | "Look") {
                    assert_eq!(
                        ann.get("destructiveHint").and_then(|v| v.as_bool()),
                        Some(false),
                        "{mode} tool {name} must advertise destructiveHint: false"
                    );
                    assert_eq!(
                        ann.get("openWorldHint").and_then(|v| v.as_bool()),
                        Some(false),
                        "{mode} tool {name} must advertise openWorldHint: false"
                    );
                }
                if name == "SiteMemory" {
                    assert_eq!(
                        ann.get("idempotentHint").and_then(|v| v.as_bool()),
                        Some(true),
                        "{mode} SiteMemory must advertise idempotentHint: true"
                    );
                }
            }
        }
        let _ = std::fs::remove_file(&tmp_nodes);
    }
}

#[cfg(test)]
mod lean_list_tests {
    use super::*;

    #[test]
    fn every_client_gets_every_tool_and_option_said_once() {
        let full: Value = serde_json::from_str(TOOLS_JSON).unwrap();
        let sent = &tools_list()["tools"];
        for full in full["tools"].as_array().unwrap() {
            let sent = sent.as_array().unwrap().iter().find(|t| t["name"] == full["name"]).expect("tool kept");
            for option in full["inputSchema"]["properties"].as_object().into_iter().flat_map(|p| p.keys()) {
                assert!(sent["inputSchema"]["properties"].get(option).is_some(), "{} lost {option}", full["name"]);
            }
        }
        let text = sent.to_string();
        assert!(!text.contains("\"null\"") && !text.contains("Keywords:"));
        let before = assembled_list()["tools"].to_string().len();
        eprintln!("tool list: {before} bytes before trimming, {} sent", text.len());
        assert!(text.len() * 10 <= before * 9, "{before} to {}", text.len());
    }
}

#[cfg(test)]
mod linked_reach_tests {
    use super::*;

    #[test]
    fn a_batch_naming_another_computer_is_seen_at_any_depth() {
        let mine = |q: &str| crate::hub::names(q, "Test Mac mini", &["studio".to_string()]);
        let here = json!({"steps":[{"tool":"Wait","args":{"duration":1}},{"tool":"Wait","computer":"local"},{"tool":"Wait","computer":"studio"}]});
        assert_eq!(names_another(&here, &mine), None);
        for call in [
            json!({"steps":[{"tool":"Wait","computer":"laptop-two"}]}),
            json!({"steps":[{"tool":"Wait","args":{"computer":"MacBook Pro"}}]}),
            json!({"steps":[{"tool":"Batch","args":{"steps":[{"tool":"Wait","computer":"MacBook Pro"}]}}]}),
            json!({"computers":"all","steps":[]}),
            json!({"computers":["mini","MacBook Pro"],"steps":[]}),
        ] {
            assert!(names_another(&call, &mine).is_some(), "{call}");
        }
    }

    #[test]
    fn a_computer_answers_to_its_own_names_only() {
        for q in ["mini", "mac mini", "Test Mac mini", "this", "local", "mac", "my computer"] {
            assert!(crate::hub::names(q, "Test Mac mini", &[]), "{q}");
        }
        for q in ["MacBook Pro", "macbook", "mac studio", "studio two"] {
            assert!(!crate::hub::names(q, "Test Mac mini", &[]), "{q}");
        }
    }
}
