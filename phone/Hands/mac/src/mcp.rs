//! The same phone over MCP on stdin and stdout, so any agent and any model can use it.
//! One tool with an `action`, so that adding an ability never changes the tool list.

use crate::session::{found, told, Session};
use serde_json::{json, Value};
use std::io::{BufRead, Write};

const VERBS: &str = "Act lines, one per array item, run in order until one fails:
tap #id | tap words (what it says, no look needed) | tap x y | dclick #id | press #id [seconds] (long press) | drag #a #b | swipe up|down|left|right | swipe #id left (row actions)
stroke x y x y ... (one finger path through every point, to draw)
scroll up|down|left|right [times] | scroll to words | scroll to up words | refresh | pinch #id 2 | rotate #id 90
type text (tap a field first) | key return | open App name, bundle id or URL | in App | orient portrait|left|right
back | home | switcher | notifications | control | wait 1
To point something out to the owner (lines in a row make one picture; it stays until your next action or their tap; unmark clears it):
highlight words or #id [as note] | circle x y [r] [note] | box x y w h [note] | arrow x y x2 y2 [note] | label x y words | scribble x y x y ...
Proof lines, checked on the phone with no extra look, after the line they prove:
expect words (waits for words that newly appear) | gone words (waits for words to leave)
hold 5 why (3 to 15 s countdown before something hard to take back; a stop keeps the rest from running)
Anything that showed and left while the lines ran is reported as Seen meanwhile.";

fn tool() -> Value {
    json!({
        "name": "phone",
        "description": format!("Drive the owner's iPhone. look returns the screen as text with an id per element; act performs lines and returns the new screen, so look is only needed first. strip is one picture of the frames seen while the last act ran. {VERBS}"),
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["look", "act", "screenshot", "strip", "apps", "status"]},
                "lines": {"type": "array", "items": {"type": "string"}, "description": "for act"},
                "find": {"type": "string", "description": "for look: only the lines saying these words"}
            },
            "required": ["action"]
        }
    })
}

fn call(args: &Value) -> Result<Value, String> {
    let mut session = Session::current()?;
    let text = |t: String| json!({"content": [{"type": "text", "text": t}]});
    match args["action"].as_str().unwrap_or("") {
        "look" => {
            let outline = session.outline()?;
            Ok(text(match args["find"].as_str().filter(|words| !words.trim().is_empty()) {
                Some(words) => found(&outline, words),
                None => outline,
            }))
        }
        "act" => {
            let lines: Vec<String> = args["lines"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| l.as_str().map(str::to_string))
                .collect();
            if lines.is_empty() {
                return Err("act needs lines".into());
            }
            let reply = session.act(&lines)?;
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "screenshot" => Ok(json!({"content": [
            {"type": "image", "mimeType": "image/jpeg", "data": base64(&session.screenshot()?)}
        ]})),
        "strip" => Ok(json!({"content": [
            {"type": "image", "mimeType": "image/jpeg", "data": base64(&session.strip()?)}
        ]})),
        "apps" => Ok(text(
            session.apps()?.into_iter().map(|(n, id)| format!("{n}  {id}")).collect::<Vec<_>>().join("\n"),
        )),
        "status" => Ok(text(format!("{}: {:?}", session.device.name, session.state()))),
        other => Err(format!("unknown action {other}")),
    }
}

fn answer(request: &Value) -> Option<Value> {
    // A message without an id is a notification and gets no answer.
    let id = request.get("id")?.clone();
    let ok = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
    Some(match request["method"].as_str().unwrap_or("") {
        "initialize" => ok(json!({
            "protocolVersion": request["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "pilot-hands", "version": env!("CARGO_PKG_VERSION")}
        })),
        "ping" => ok(json!({})),
        "tools/list" => ok(json!({"tools": [tool()]})),
        "tools/call" => ok(call(&request["params"]["arguments"])
            .unwrap_or_else(|why| json!({"isError": true, "content": [{"type": "text", "text": why}]}))),
        _ => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "unknown method"}}),
    })
}

pub fn serve() -> Result<(), String> {
    let out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        let Ok(request) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(reply) = answer(&request) {
            let mut out = out.lock();
            writeln!(out, "{reply}").and_then(|_| out.flush()).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn base64(data: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | (b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { TABLE[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_pads() {
        assert_eq!(base64(b"M"), "TQ==");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Many"), "TWFueQ==");
    }

    #[test]
    fn a_client_can_shake_hands_and_see_one_tool() {
        let hello = answer(&json!({"id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}})).unwrap();
        assert_eq!(hello["result"]["protocolVersion"], "2025-03-26");
        assert!(answer(&json!({"method": "notifications/initialized"})).is_none());
        let tools = answer(&json!({"id": 2, "method": "tools/list"})).unwrap();
        assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 1);
    }
}
