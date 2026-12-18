//! The same phone over MCP on stdin and stdout, so any agent and any model can use it.
//! One tool with an `action`, so that adding an ability never changes the tool list.

use crate::session::{found, told, Session};
use serde_json::{json, Value};
use std::io::{BufRead, Write};

const VERBS: &str = "Act lines, one per array item, run in order until one fails:
tap #12 (an id on the screen) | tap Sign In (its text, even further down the page: no look or scroll needed) | tap x y | dclick #12 | press #12 [seconds] (long press) | drag #12 #30 | swipe up|down|left|right | swipe #12 left (row actions)
stroke x y x y ... (one finger path through every point, to draw)
scroll up|down|left|right [times] | scroll to Privacy | scroll to up Privacy | refresh | pinch #12 2 | rotate #12 90
type text (tap a field first) | key return | open App name, bundle id or URL | in App | orient portrait|left|right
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
                "action": {"type": "string", "enum": ["look", "act", "screenshot", "strip", "replay", "watch", "apps", "status", "annotate", "annotate_clear"]},
                "shapes": {"type": "array", "items": {"type": "object"}, "description": "for annotate, in screen points"},
                "region": {"type": "array", "items": {"type": "integer"}, "description": "for screenshot: [x, y, width, height] in screen points, to zoom into that part"},                "tag": {"type": "string", "description": "for annotate_clear: only marks with this tag"},
                "lines": {"type": "array", "items": {"type": "string"}, "description": "for act"},
                "ttl_ms": {"type": "integer", "description": "for annotate: how long marks stay (a shape's own ttl_ms wins). Default: as long as the words take to read, 12000 at least, 600000 for drawings. 0 stays until annotate_clear or the next action."},
                "seconds": {"type": "number", "description": "for watch: how long to keep looking first (up to 30, 8 if left out)"},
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
            let reply = session.act_seeing(&lines, args["see"].as_bool())?;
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
}
