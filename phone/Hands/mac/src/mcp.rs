//! The same phone over MCP on stdin and stdout, so any agent and any model can use it.
//! One tool with an `action`, so that adding an ability never changes the tool list.

use crate::session::{found, told, Session};
use serde_json::{json, Value};
use std::io::{BufRead, Write};

const VERBS: &str = "Act lines, one per array item, run in order until one fails:
tap #12 (an id on the screen) | tap Sign In (its text, even further down the page: no look or scroll needed) | tap x y | dclick #12 | press #12 [seconds] (long press) | drag #12 #30 | swipe up|down|left|right | swipe #12 left (row actions)
stroke x y x y ... (one finger path through every point, to draw)
scroll up|down|left|right [times] | scroll top|bottom | scroll to Privacy | scroll to up Privacy | refresh | pinch #12 2 | rotate #12 90
type text (tap a field first) | type --clear text | replace text (single-round-trip clear + type + verify) | clear (empty focused field) | key return | open App name, bundle id or URL | in App | orient portrait|left|right
beside App (unfolded screen only, the header says which: puts App next to the one in front, checked. Do it when asked, or when you would otherwise keep switching between reading one app and typing in another. Then `in App` picks which side the next lines and looks use; open App replaces the right side; home ends it. A keyboard up on either side covers the bottom of both: close it before using what is under it)
status says which phone this is, folded or not, and what it can work out itself.
back | home | switcher | notifications | control | wait 1 (seldom needed: each line already waits for the screen to settle)
To point something out to the owner (marks add up and stay until your next action or their tap; unmark clears them):
highlight|circle|box|arrow WHAT [as note], WHAT being #12 or its words: it is found where it is now, so use this for anything listed
circle x y [r] [note] | box x y w h [note] | arrow x y x2 y2 [note] | label x y any text | scribble x y x y ...
card (a small live copy of the screen that floats over the app, ripples where you touch and says what you are doing, for the owner watching the phone) | card off
To draw exactly what the desktop's annotate draws, use action annotate with shapes: {kind: circle x y radius | rect x y w h | arrow x y x2 y2 | callout x y label | draw strokes [{d, color, width, fill}]}, any with color, label, tag; annotate_clear [tag] takes them off.
Proof lines, checked on the phone with no extra look, after the line they prove:
expect Saved (waits for that text to newly appear) | gone Loading (waits for that text to leave)
hold 5 why (3 to 15 s countdown before something hard to take back; a stop keeps the rest from running)
Anything that showed and left while the lines ran is reported as Seen meanwhile.";

fn tool() -> Value {
    json!({
        "name": "phone",
        "description": format!("Drive the owner's iPhone. look returns the screen as text with an id per element. act performs lines and returns the new screen with its ids, so never look right after act. replay is one picture of the frames seen while the last act ran; watch is the same after watching for seconds (strip is the old name for both). {VERBS}"),
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["look", "find", "act", "batch", "wait_for", "scroll_to", "double_tap", "long_press", "screenshot", "strip", "replay", "watch", "apps", "status", "annotate", "annotate_clear"]},
                "shapes": {"type": "array", "items": {"type": "object"}, "description": "for annotate, in screen points"},
                "region": {"type": "array", "items": {"type": "integer"}, "description": "for screenshot: [x, y, width, height] in screen points, to zoom into that part"},
                "tag": {"type": "string", "description": "for annotate_clear: only marks with this tag"},
                "lines": {"type": "array", "items": {"type": "string"}, "description": "for act"},
                "steps": {"type": "array", "items": {"type": "object"}, "description": "for batch: 1..24 structured steps ({op: tap|type|scroll|wait|key|expect|gone, ...}; type supports clear:true for single-round-trip clear+type)"},
                "stop_on_drift": {"type": "boolean", "description": "for batch: stop cleanly if a non-navigating step drifts to another app (default true)"},
                "text": {"type": "string", "description": "for wait_for or scroll_to: target text to wait for or scroll into view, returning fresh frame and matched label/rect"},
                "gone": {"type": "string", "description": "for wait_for: wait until this text disappears from screen, returning fresh frame"},
                "timeout": {"type": "number", "description": "for wait_for: maximum seconds to wait (0.2..30.0, default 8.0)"},
                "direction": {"type": "string", "enum": ["down", "up"], "description": "for scroll_to: scroll direction (default down)"},
                "max_flicks": {"type": "integer", "description": "for scroll_to: maximum bounded flicks (1..12, default 8)"},
                "query": {"type": "string", "description": "for find: comma-separated words to filter the live screen tree, returning only matching controls + fresh frame"},
                "word_boundary": {"type": "boolean", "description": "for find: match whole words instead of substrings (default false)"},
                "limit": {"type": "integer", "description": "for find: max matching controls returned (1..50, default 20)"},
                "target": {"type": "string", "description": "for double_tap or long_press: element id (#12) or label"},
                "x": {"type": "integer", "description": "for double_tap or long_press: x coordinate in screen points"},
                "y": {"type": "integer", "description": "for double_tap or long_press: y coordinate in screen points"},
                "ttl_ms": {"type": "integer", "description": "for annotate: how long marks stay (a shape's own ttl_ms wins). Default: as long as the words take to read, 12000 at least, 600000 for drawings. 0 stays until annotate_clear or the next action."},
                "seconds": {"type": "number", "description": "for watch: how long to keep looking first (up to 30, 8 if left out)"},
                "frame": {"type": "string", "description": "for act: the frame id from the last look; if the screen has changed since, nothing is touched and the reply says what changed"},
                "see": {"type": "boolean", "description": "for act and annotate: also return a small picture of where you acted (170 to 550 tokens). Only when the text reply cannot answer it: drawings, colours, pictures. Drawings return one unless false."},
                "find": {"type": "string", "description": "for look: only the lines saying these words (commas between several), further down the page included"}
            },
            "required": ["action"]
        }
    })
}

/// The screen this agent was handed last, so a look that would only repeat it can say so.
#[derive(Default)]
struct Handed(Option<String>);

impl Handed {
    /// What a look sends. A repeat is named once; asked again it comes in full, so an
    /// agent that has lost the list can always get it.
    fn look(&mut self, outline: String) -> String {
        if self.0.as_deref() == Some(outline.trim_end()) {
            self.0 = None;
            return "Same screen as in the last reply, ids included. Look again for the full list.".into();
        }
        self.0 = Some(outline.trim_end().to_string());
        outline
    }

    /// An act that saw no change sends no screen, and the one handed before still holds.
    fn acted(&mut self, reply: &Value) {
        if let Some(now) = reply["now"].as_str() {
            if let Some(at) = now.find("Window: ") {
                self.0 = Some(now[at..].trim_end().to_string());
            }
        }
    }
}

fn call(args: &Value, handed: &mut Handed) -> Result<Value, String> {
    let mut session = Session::current()?;
    let text = |t: String| json!({"content": [{"type": "text", "text": t}]});
    match args["action"].as_str().unwrap_or("") {
        "look" => {
            Ok(text(match args["find"].as_str().filter(|words| !words.trim().is_empty()) {
                Some(words) => found(&session.whole_outline()?, words),
                None => handed.look(session.outline()?),
            }))
        }
        action @ ("act" | "annotate" | "annotate_clear") => {
            let lines = lines_for(action, args)?;
            let reply = session.act_bound(&lines, args["see"].as_bool(), args["frame"].as_str())?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            if let (Some(picture), Some(content)) = (reply["see"].as_str(), result["content"].as_array_mut()) {
                content.push(json!({"type": "image", "mimeType": "image/jpeg", "data": picture}));
            }
            Ok(result)
        }
        "batch" => {
            let steps = compile_batch_steps(args)?;
            let stop_on_drift = args["stop_on_drift"].as_bool().unwrap_or(true);
            let reply = session.batch_bound(&steps, args["see"].as_bool(), args["frame"].as_str(), stop_on_drift)?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            if let (Some(picture), Some(content)) = (reply["see"].as_str(), result["content"].as_array_mut()) {
                content.push(json!({"type": "image", "mimeType": "image/jpeg", "data": picture}));
            }
            Ok(result)
        }
        "wait_for" => {
            let (want_text, want_gone, timeout) = compile_wait_for_args(args)?;
            let reply = session.wait_for(want_text.as_deref(), want_gone.as_deref(), timeout)?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "scroll_to" => {
            let (want_text, direction, max_flicks) = compile_scroll_to_args(args)?;
            let reply = session.scroll_to(&want_text, &direction, max_flicks)?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "find" => {
            let (query, word_boundary, limit) = compile_find_args(args)?;
            let reply = session.find_controls(&query, word_boundary, limit)?;
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "double_tap" => {
            let (target, coords) = compile_target_or_coords(args, "double_tap")?;
            let reply = session.double_tap_bound(target.as_deref(), coords, args["see"].as_bool(), args["frame"].as_str())?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            if let (Some(picture), Some(content)) = (reply["see"].as_str(), result["content"].as_array_mut()) {
                content.push(json!({"type": "image", "mimeType": "image/jpeg", "data": picture}));
            }
            Ok(result)
        }
        "long_press" => {
            let (target, coords) = compile_target_or_coords(args, "long_press")?;
            let seconds = match args.get("seconds") {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let s = v.as_f64().ok_or("long_press seconds must be a number")?;
                    if !s.is_finite() || s <= 0.0 {
                        return Err("long_press seconds must be positive".into());
                    }
                    Some(s.clamp(0.2, 10.0))
                }
            };
            let reply = session.long_press_bound(target.as_deref(), coords, seconds, args["see"].as_bool(), args["frame"].as_str())?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            if let (Some(picture), Some(content)) = (reply["see"].as_str(), result["content"].as_array_mut()) {
                content.push(json!({"type": "image", "mimeType": "image/jpeg", "data": picture}));
            }
            Ok(result)
        }
        "screenshot" => {
            let region = match args["region"].as_array().map(|r| r.iter().filter_map(Value::as_i64).collect::<Vec<_>>()) {
                Some(r) if r.len() == 4 && r[2] > 0 && r[3] > 0 => Some([r[0], r[1], r[2], r[3]]),
                Some(_) => return Err("region is [x, y, width, height] in points".into()),
                None => None,
            };
            Ok(json!({"content": [
                {"type": "image", "mimeType": "image/jpeg", "data": base64(&session.screenshot_of(region)?)}
            ]}))
        }        // replay and watch are the desktop's names for the two ways of asking for a strip.
        word @ ("strip" | "replay" | "watch") => Ok(match session.strip(args["seconds"].as_f64().unwrap_or(if word == "watch" { 8.0 } else { 0.0 }))? {
            Ok(sheet) => json!({"content": [{"type": "image", "mimeType": "image/jpeg", "data": base64(&sheet)}]}),
            Err(words) => text(words),
        }),
        "apps" => Ok(text(
            session.apps()?.into_iter().map(|(n, id)| format!("{n}  {id}")).collect::<Vec<_>>().join("\n"),
        )),
        "status" => Ok(text({
            let mut said = format!("{}: {:?}", session.device.name, session.state());
            if let Some(profile) = session.profile() {
                said.push('\n');
                said.push_str(&profile);
            }
            said
        })),
        other => Err(format!("unknown action {other}")),
    }
}

/// The call's `ttl_ms` goes to every shape that does not say its own.
fn timed(shapes: &[Value], ttl_ms: Option<u64>) -> Vec<Value> {
    let mut shapes = shapes.to_vec();
    if let Some(ttl) = ttl_ms {
        for shape in shapes.iter_mut().filter_map(Value::as_object_mut) {
            shape.entry("ttl_ms").or_insert(json!(ttl));
        }
    }
    shapes
}

/// The act lines an action stands for.
fn lines_for(action: &str, args: &Value) -> Result<Vec<String>, String> {
    let lines: Vec<String> = match action {
        "annotate" => match args["shapes"].as_array() {
            Some(shapes) if !shapes.is_empty() => vec![format!("annotate {}", Value::Array(timed(shapes, args["ttl_ms"].as_u64())))],
            _ => return Err("annotate needs shapes".into()),
        },
        "annotate_clear" => vec![match args["tag"].as_str().filter(|tag| !tag.is_empty()) {
            Some(tag) => format!("unmark {tag}"),
            None => "unmark".into(),
        }],
        _ => args["lines"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(str::to_string)).collect(),
    };
    match lines.is_empty() {
        true => Err("act needs lines".into()),
        false => Ok(lines),
    }
}

/// Validates and normalizes structured `batch` steps before sending `POST /batch`.
fn compile_batch_steps(args: &Value) -> Result<Vec<Value>, String> {
    let raw = args["steps"].as_array().ok_or("batch needs steps")?;
    if raw.is_empty() || raw.len() > 24 {
        return Err("batch needs between 1 and 24 steps".into());
    }
    let mut out = Vec::with_capacity(raw.len());
    for (idx, item) in raw.iter().enumerate() {
        let obj = item.as_object().ok_or_else(|| format!("step {} must be an object", idx + 1))?;
        let op = obj
            .get("op")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("step {} missing op", idx + 1))?;
        let mut norm = serde_json::Map::new();
        norm.insert("op".into(), json!(op));
        if let Some(ef) = obj.get("expected_frame").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            norm.insert("expected_frame".into(), json!(ef));
        }
        match op.as_str() {
            "tap" => {
                if let Some(target) = obj.get("target").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    norm.insert("target".into(), json!(target));
                } else if let (Some(x), Some(y)) = (obj.get("x").and_then(Value::as_i64), obj.get("y").and_then(Value::as_i64)) {
                    norm.insert("x".into(), json!(x));
                    norm.insert("y".into(), json!(y));
                } else {
                    return Err(format!("step {} (tap) needs target or x/y", idx + 1));
                }
            }
            "type" => {
                let text = obj
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("step {} (type) needs non-empty text", idx + 1))?;
                norm.insert("text".into(), json!(text));
                if obj.get("clear").and_then(Value::as_bool) == Some(true) {
                    norm.insert("clear".into(), json!(true));
                }
            }
            "scroll" => {
                if let Some(to) = obj.get("to").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    norm.insert("to".into(), json!(to));
                    if let Some(dir) = obj.get("direction").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase()) {
                        if dir == "up" || dir == "down" {
                            norm.insert("direction".into(), json!(dir));
                        }
                    }
                } else if let Some(dir) = obj.get("direction").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase()) {
                    if !matches!(dir.as_str(), "up" | "down" | "left" | "right" | "top" | "bottom") {
                        return Err(format!("step {} (scroll) has invalid direction {dir}", idx + 1));
                    }
                    norm.insert("direction".into(), json!(dir));
                    if let Some(times) = obj.get("times").and_then(Value::as_u64) {
                        norm.insert("times".into(), json!(times.clamp(1, 8)));
                    }
                } else {
                    return Err(format!("step {} (scroll) needs direction or to", idx + 1));
                }
            }
            "wait" => {
                let seconds = obj.get("seconds").and_then(Value::as_f64).unwrap_or(0.5);
                if !seconds.is_finite() || seconds < 0.0 {
                    return Err(format!("step {} (wait) needs non-negative seconds", idx + 1));
                }
                norm.insert("seconds".into(), json!(seconds.min(10.0)));
            }
            "key" => {
                let name = obj
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("step {} (key) needs name", idx + 1))?;
                norm.insert("name".into(), json!(name));
            }
            "expect" | "gone" => {
                let text = obj
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("step {} ({op}) needs text", idx + 1))?;
                norm.insert("text".into(), json!(text));
            }
            other => return Err(format!("step {} has unsupported op {other}", idx + 1)),
        }
        out.push(Value::Object(norm));
    }
    Ok(out)
}

/// Validates and clamps `wait_for` arguments before sending `POST /wait_for`.
fn compile_wait_for_args(args: &Value) -> Result<(Option<String>, Option<String>, f64), String> {
    let want_text = args["text"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let want_gone = args["gone"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if want_text.is_none() && want_gone.is_none() {
        return Err("wait_for needs non-empty text or gone".into());
    }
    let timeout = match args.get("timeout") {
        None | Some(Value::Null) => 8.0,
        Some(v) => {
            let raw = v.as_f64().ok_or("wait_for timeout must be a number")?;
            if !raw.is_finite() || raw <= 0.0 {
                return Err("wait_for timeout must be positive".into());
            }
            raw.clamp(0.2, 30.0)
        }
    };
    Ok((want_text, want_gone, timeout))
}

/// Validates and clamps `scroll_to` arguments before sending `POST /scroll_to`.
fn compile_scroll_to_args(args: &Value) -> Result<(String, String, u64), String> {
    let want_text = args["text"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or("scroll_to needs non-empty text")?;
    let direction = match args.get("direction") {
        None | Some(Value::Null) => "down".to_string(),
        Some(v) => {
            let d = v
                .as_str()
                .map(|s| s.trim().to_ascii_lowercase())
                .ok_or("scroll_to direction must be down or up")?;
            if d != "down" && d != "up" {
                return Err("scroll_to direction must be down or up".into());
            }
            d
        }
    };
    let max_flicks = match args.get("max_flicks") {
        None | Some(Value::Null) => 8,
        Some(v) => {
            let n = v.as_u64().ok_or("scroll_to max_flicks must be a positive integer")?;
            if n == 0 {
                return Err("scroll_to max_flicks must be >= 1".into());
            }
            n.clamp(1, 12)
        }
    };
    Ok((want_text, direction, max_flicks))
}

/// Validates and clamps `find` arguments before sending `POST /find`.
fn compile_find_args(args: &Value) -> Result<(String, bool, u64), String> {
    let query = args["query"]
        .as_str()
        .or_else(|| args["find"].as_str())
        .or_else(|| args["text"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or("find needs non-empty query")?;
    let word_boundary = args["word_boundary"].as_bool().unwrap_or(false);
    let limit = match args.get("limit") {
        None | Some(Value::Null) => 20,
        Some(v) => {
            let n = v.as_u64().ok_or("find limit must be a positive integer")?;
            if n == 0 {
                return Err("find limit must be >= 1".into());
            }
            n.clamp(1, 50)
        }
    };
    Ok((query, word_boundary, limit))
}

/// Validates target label/id or `(x, y)` coordinates for `double_tap` and `long_press`.
fn compile_target_or_coords(args: &Value, action: &str) -> Result<(Option<String>, Option<(i64, i64)>), String> {
    if let Some(target) = args["target"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return Ok((Some(target.to_string()), None));
    }
    if let (Some(x), Some(y)) = (args["x"].as_i64(), args["y"].as_i64()) {
        return Ok((None, Some((x, y))));
    }
    Err(format!("{action} needs target or x/y"))
}

fn answer(request: &Value, handed: &mut Handed) -> Option<Value> {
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
        "tools/call" => ok(call(&request["params"]["arguments"], handed)
            .unwrap_or_else(|why| json!({"isError": true, "content": [{"type": "text", "text": why}]}))),
        _ => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "unknown method"}}),
    })
}

pub fn serve() -> Result<(), String> {
    let out = std::io::stdout();
    let mut handed = Handed::default();
    for line in std::io::stdin().lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        let Ok(request) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(reply) = answer(&request, &mut handed) {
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
    fn annotate_is_one_line_of_json_and_clear_takes_a_tag() {
        let shapes = json!({"shapes": [{"kind": "circle", "x": 1, "y": 2, "radius": 3}]});
        let lines = lines_for("annotate", &shapes).unwrap();
        assert!(lines.len() == 1 && lines[0].starts_with("annotate [{") && !lines[0].contains('\n'));
        let timed = lines_for("annotate", &json!({"ttl_ms": 0, "shapes": [{"kind": "circle"}, {"kind": "circle", "ttl_ms": 9}]})).unwrap();
        assert!(timed[0].contains(r#""ttl_ms":0"#) && timed[0].contains(r#""ttl_ms":9"#));
        assert_eq!(lines_for("annotate_clear", &json!({"tag": "a"})).unwrap(), ["unmark a"]);
        assert_eq!(lines_for("annotate_clear", &json!({})).unwrap(), ["unmark"]);
        assert!(lines_for("annotate", &json!({})).is_err());
    }

    #[test]
    fn a_client_can_shake_hands_and_see_one_tool() {
        let handed = &mut Handed::default();
        let hello = answer(&json!({"id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}), handed).unwrap();
        assert_eq!(hello["result"]["protocolVersion"], "2025-03-26");
        assert!(answer(&json!({"method": "notifications/initialized"}), handed).is_none());
        let tools = answer(&json!({"id": 2, "method": "tools/list"}), handed).unwrap();
        assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_look_that_only_repeats_the_last_reply_says_so_once() {
        let screen = "Window: a.b | A | screen 1x2\n(1,2) button \"Go\"  [id:1]";
        let mut handed = Handed::default();
        handed.acted(&json!({"now": format!("Now: settled 5 ms after the action. {screen}\n")}));
        assert!(handed.look(screen.to_string()).starts_with("Same screen"));
        assert_eq!(handed.look(screen.to_string()), screen);
        assert!(handed.look(screen.to_string()).starts_with("Same screen"));
        assert_eq!(handed.look(screen.replace("Go", "Stop")), screen.replace("Go", "Stop"));
        handed.acted(&json!({"ok": true, "now": "Now: no change seen in 9 ms. Ids unchanged."}));
        assert!(handed.look(screen.replace("Go", "Stop")).starts_with("Same screen"));
    }

    #[test]
    fn batch_validates_structured_steps_and_preserves_single_tool() {
        let tools = answer(&json!({"id": 9, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        assert!(actions.iter().any(|v| v == "batch"));

        let compiled = compile_batch_steps(&json!({
            "steps": [
                {"op": "tap", "target": "#4", "expected_frame": "60c2c821"},
                {"op": "type", "text": "Holo-Pilot-4B", "clear": true},
                {"op": "scroll", "direction": "bottom"},
                {"op": "wait", "seconds": 0.25},
                {"op": "expect", "text": "Saved"}
            ]
        })).unwrap();
        assert_eq!(compiled.len(), 5);
        assert_eq!(compiled[0]["expected_frame"], "60c2c821");
        assert_eq!(compiled[1]["clear"], true);
        assert_eq!(compiled[2]["direction"], "bottom");

        assert!(compile_batch_steps(&json!({"steps": []})).is_err());
        assert!(compile_batch_steps(&json!({"steps": [{"op": "tap"}]})).is_err());
        assert!(compile_batch_steps(&json!({"steps": [{"op": "type", "text": ""}]})).is_err());
        assert!(compile_batch_steps(&json!({"steps": [{"op": "scroll", "direction": "sideways"}]})).is_err());
        assert!(compile_batch_steps(&json!({"steps": [{"op": "bogus"}]})).is_err());
        let too_many: Vec<Value> = (0..25).map(|_| json!({"op": "wait", "seconds": 0.1})).collect();
        assert!(compile_batch_steps(&json!({"steps": too_many})).is_err());
    }

    #[test]
    fn wait_for_validates_bounds_and_preserves_single_tool() {
        let tools = answer(&json!({"id": 10, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        assert!(actions.iter().any(|v| v == "wait_for"));

        let (t, g, to) = compile_wait_for_args(&json!({"text": "  Saved  "})).unwrap();
        assert_eq!(t.as_deref(), Some("Saved"));
        assert_eq!(g, None);
        assert_eq!(to, 8.0);

        let (t2, g2, to2) = compile_wait_for_args(&json!({"gone": "Loading", "timeout": 99.0})).unwrap();
        assert_eq!(t2, None);
        assert_eq!(g2.as_deref(), Some("Loading"));
        assert_eq!(to2, 30.0);

        let (_, _, to_min) = compile_wait_for_args(&json!({"text": "Done", "timeout": 0.05})).unwrap();
        assert_eq!(to_min, 0.2);

        assert!(compile_wait_for_args(&json!({})).is_err());
        assert!(compile_wait_for_args(&json!({"text": "   ", "gone": ""})).is_err());
        assert!(compile_wait_for_args(&json!({"text": "Done", "timeout": -1.0})).is_err());
        assert!(compile_wait_for_args(&json!({"text": "Done", "timeout": 0.0})).is_err());
    }

    #[test]
    fn scroll_to_validates_bounds_and_preserves_single_tool() {
        let tools = answer(&json!({"id": 11, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        assert!(actions.iter().any(|v| v == "scroll_to"));

        let (t, d, m) = compile_scroll_to_args(&json!({"text": "  Privacy  "})).unwrap();
        assert_eq!(t, "Privacy");
        assert_eq!(d, "down");
        assert_eq!(m, 8);

        let (t2, d2, m2) = compile_scroll_to_args(&json!({"text": "Top Item", "direction": "UP", "max_flicks": 99})).unwrap();
        assert_eq!(t2, "Top Item");
        assert_eq!(d2, "up");
        assert_eq!(m2, 12);

        assert!(compile_scroll_to_args(&json!({})).is_err());
        assert!(compile_scroll_to_args(&json!({"text": "   "})).is_err());
        assert!(compile_scroll_to_args(&json!({"text": "Privacy", "direction": "left"})).is_err());
        assert!(compile_scroll_to_args(&json!({"text": "Privacy", "max_flicks": 0})).is_err());
    }

    #[test]
    fn find_double_tap_long_press_validate_and_preserve_single_tool() {
        let tools = answer(&json!({"id": 12, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        for name in ["find", "double_tap", "long_press"] {
            assert!(actions.iter().any(|v| v == name), "missing action {name}");
        }

        let (q, wb, lim) = compile_find_args(&json!({"query": " Sign In ", "word_boundary": true, "limit": 99})).unwrap();
        assert_eq!(q, "Sign In");
        assert!(wb);
        assert_eq!(lim, 50);
        assert!(compile_find_args(&json!({})).is_err());
        assert!(compile_find_args(&json!({"query": "ok", "limit": 0})).is_err());

        let (t, c) = compile_target_or_coords(&json!({"target": "#7"}), "double_tap").unwrap();
        assert_eq!(t.as_deref(), Some("#7"));
        assert_eq!(c, None);
        let (t2, c2) = compile_target_or_coords(&json!({"x": 120, "y": 300}), "long_press").unwrap();
        assert_eq!(t2, None);
        assert_eq!(c2, Some((120, 300)));
        assert!(compile_target_or_coords(&json!({}), "long_press").is_err());
    }
}
