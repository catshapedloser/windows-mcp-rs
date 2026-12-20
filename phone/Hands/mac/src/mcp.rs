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
    let mut props = serde_json::Map::new();
    props.insert("action".into(), json!({"type": "string", "enum": ["look", "find", "act", "batch", "form_fill", "screen_delta", "crop_png", "collect_list", "clipboard_get", "clipboard_set", "press_keys", "wait_for", "assert_screen", "scroll_to", "double_tap", "long_press", "drag", "swipe", "read_value", "home", "edge_back", "open_app", "screenshot", "strip", "replay", "watch", "apps", "status", "annotate", "annotate_clear"]}));
    props.insert("shapes".into(), json!({"type": "array", "items": {"type": "object"}, "description": "for annotate, in screen points"}));
    props.insert("region".into(), json!({"type": "array", "items": {"type": "integer"}, "description": "for screenshot or crop_png: [x, y, width, height] in screen points"}));
    props.insert("padding".into(), json!({"type": "integer", "description": "for crop_png with target: extra margin in screen points around the element (0..80, default 8)"}));
    props.insert("max_items".into(), json!({"type": "integer", "description": "for collect_list: maximum deduplicated items to collect across flicks (1..200, default 80)"}));
    props.insert("keys".into(), json!({"type": "array", "items": {"type": "string"}, "description": "for press_keys: 1..8 focused key actions (select_all, copy, paste, cut, undo, redo, return, tab, escape, backspace)"}));
    props.insert("key".into(), json!({"type": "string", "description": "for press_keys: single focused key action"}));
    props.insert("mode".into(), json!({"type": "string", "enum": ["appear", "disappear", "text_contains", "settle"], "description": "for wait_for: on-device polling condition"}));
    props.insert("timeout_ms".into(), json!({"type": "integer", "description": "for wait_for: bounded polling timeout in milliseconds (100..10000)"}));
    props.insert("interval_ms".into(), json!({"type": "integer", "description": "for wait_for: polling interval in milliseconds (100..1000, default 250)"}));
    props.insert("must_contain".into(), json!({"type": "array", "items": {"type": "string"}, "description": "for assert_screen: 1..16 strings that must appear on the live screen (secure fields masked)"}));
    props.insert("must_not_contain".into(), json!({"type": "array", "items": {"type": "string"}, "description": "for assert_screen: 1..16 strings that must not appear on the live screen"}));
    props.insert("expected_app".into(), json!({"type": "string", "description": "for assert_screen: expected foreground bundle id or app name"}));
    props.insert("tag".into(), json!({"type": "string", "description": "for annotate_clear: only marks with this tag"}));
    props.insert("lines".into(), json!({"type": "array", "items": {"type": "string"}, "description": "for act"}));
    props.insert("steps".into(), json!({"type": "array", "items": {"type": "object"}, "description": "for batch: 1..24 structured steps ({op: tap|type|scroll|wait|key|expect|gone, ...}; type supports clear:true for single-round-trip clear+type)"}));
    props.insert("stop_on_drift".into(), json!({"type": "boolean", "description": "for batch: stop cleanly if a non-navigating step drifts to another app (default true)"}));
    props.insert("text".into(), json!({"type": "string", "description": "for wait_for or scroll_to: target text to wait for or scroll into view, returning fresh frame and matched label/rect"}));
    props.insert("gone".into(), json!({"type": "string", "description": "for wait_for: wait until this text disappears from screen, returning fresh frame"}));
    props.insert("timeout".into(), json!({"type": "number", "description": "for wait_for: maximum seconds to wait (0.2..30.0, default 8.0)"}));
    props.insert("direction".into(), json!({"type": "string", "enum": ["down", "up", "left", "right"], "description": "for scroll_to (down|up) or drag/swipe (up|down|left|right)"}));
    props.insert("max_flicks".into(), json!({"type": "integer", "description": "for scroll_to: maximum bounded flicks (1..12, default 8)"}));
    props.insert("query".into(), json!({"type": "string", "description": "for find: comma-separated words to filter the live screen tree, returning only matching controls + fresh frame"}));
    props.insert("word_boundary".into(), json!({"type": "boolean", "description": "for find: match whole words instead of substrings (default false)"}));
    props.insert("limit".into(), json!({"type": "integer", "description": "for find: max matching controls returned (1..50, default 20)"}));
    props.insert("target".into(), json!({"type": "string", "description": "for double_tap, long_press, swipe, or read_value: element id (#12) or label"}));
    props.insert("x".into(), json!({"type": "integer", "description": "for double_tap, long_press, or read_value: x coordinate in screen points"}));
    props.insert("y".into(), json!({"type": "integer", "description": "for double_tap, long_press, or read_value: y coordinate in screen points"}));
    props.insert("from".into(), json!({"type": "string", "description": "for drag/swipe: starting element id (#12) or label"}));
    props.insert("to".into(), json!({"type": "string", "description": "for drag/swipe: ending element id (#20) or label"}));
    props.insert("from_x".into(), json!({"type": "integer", "description": "for drag/swipe: starting x coordinate in screen points"}));
    props.insert("from_y".into(), json!({"type": "integer", "description": "for drag/swipe: starting y coordinate in screen points"}));
    props.insert("to_x".into(), json!({"type": "integer", "description": "for drag/swipe: ending x coordinate in screen points"}));
    props.insert("to_y".into(), json!({"type": "integer", "description": "for drag/swipe: ending y coordinate in screen points"}));
    props.insert("duration".into(), json!({"type": "number", "description": "for drag/swipe: gesture duration in seconds, clamped to 0.1..3.0"}));
    props.insert("max_chars".into(), json!({"type": "integer", "description": "for read_value: max untruncated characters to return (1..65536, default 16384)"}));
    props.insert("bundle_id".into(), json!({"type": "string", "description": "for open_app: strict reverse-DNS bundle id (for example com.apple.Preferences)"}));
    props.insert("fields".into(), json!({"type": "array", "items": {"type": "object"}, "description": "for form_fill: 1..12 field objects ({label|target, value, clear?:true}) filled in one round trip with readback verification and secure-field block"}));
    props.insert("since_frame".into(), json!({"type": "string", "description": "for screen_delta: prior frame id to diff against, returning only added/changed/removed controls"}));
    props.insert("max_lines".into(), json!({"type": "integer", "description": "for screen_delta: max changed/added lines to include (10..200, default 80)"}));
    props.insert("ttl_ms".into(), json!({"type": "integer", "description": "for annotate: how long marks stay (a shape's own ttl_ms wins). Default: as long as the words take to read, 12000 at least, 600000 for drawings. 0 stays until annotate_clear or the next action."}));
    props.insert("seconds".into(), json!({"type": "number", "description": "for watch (up to 30, default 8), long_press (0.2..10.0), or drag/swipe (0.1..3.0)"}));
    props.insert("frame".into(), json!({"type": "string", "description": "for act, batch, form_fill, double_tap, long_press, drag, swipe, home, edge_back, or open_app: frame id from last look; if screen changed since, nothing is touched"}));
    props.insert("see".into(), json!({"type": "boolean", "description": "for act and annotate: also return a small picture of where you acted (170 to 550 tokens). Only when the text reply cannot answer it: drawings, colours, pictures. Drawings return one unless false."}));
    props.insert("find".into(), json!({"type": "string", "description": "for look: only the lines saying these words (commas between several), further down the page included"}));

    json!({
        "name": "phone",
        "description": format!("Drive the owner's iPhone. look returns the screen as text with an id per element. act performs lines and returns the new screen with its ids, so never look right after act. replay is one picture of the frames seen while the last act ran; watch is the same after watching for seconds (strip is the old name for both). {VERBS}"),
        "inputSchema": {
            "type": "object",
            "properties": Value::Object(props),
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
            let payload = compile_wait_for_payload(args)?;
            let reply = session.wait_for_payload(&payload)?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "assert_screen" => {
            let (must_contain, must_not_contain, expected_app) = compile_assert_screen_args(args)?;
            let reply = session.assert_screen(&must_contain, &must_not_contain, expected_app.as_deref())?;
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true || reply["passed"] == false);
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
        kind @ ("drag" | "swipe") => {
            let is_swipe = kind == "swipe";
            let payload = compile_drag_args(args, is_swipe)?;
            let reply = session.drag_bound(&payload, is_swipe, args["see"].as_bool(), args["frame"].as_str())?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            if let (Some(picture), Some(content)) = (reply["see"].as_str(), result["content"].as_array_mut()) {
                content.push(json!({"type": "image", "mimeType": "image/jpeg", "data": picture}));
            }
            Ok(result)
        }
        "read_value" => {
            let (target, coords, max_chars) = compile_read_value_args(args)?;
            let reply = session.read_value(target.as_deref(), coords, max_chars)?;
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "home" => {
            let reply = session.home_bound(args["frame"].as_str())?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "edge_back" => {
            let reply = session.edge_back_bound(args["see"].as_bool(), args["frame"].as_str())?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            if let (Some(picture), Some(content)) = (reply["see"].as_str(), result["content"].as_array_mut()) {
                content.push(json!({"type": "image", "mimeType": "image/jpeg", "data": picture}));
            }
            Ok(result)
        }
        "open_app" => {
            let bundle_id = compile_open_app_args(args)?;
            let reply = session.open_app_bound(&bundle_id, args["frame"].as_str())?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "form_fill" => {
            let fields = compile_form_fill_args(args)?;
            let reply = session.form_fill_bound(&fields, args["see"].as_bool(), args["frame"].as_str())?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            if let (Some(picture), Some(content)) = (reply["see"].as_str(), result["content"].as_array_mut()) {
                content.push(json!({"type": "image", "mimeType": "image/jpeg", "data": picture}));
            }
            Ok(result)
        }
        "screen_delta" => {
            let (since_frame, max_lines) = compile_screen_delta_args(args)?;
            let reply = session.screen_delta(&since_frame, max_lines)?;
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "crop_png" => {
            let (target, region, padding) = compile_crop_png_args(args)?;
            let reply = session.crop_png_bound(target.as_deref(), region, padding, args["frame"].as_str())?;
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            if reply["ok"] == true {
                if let (Some(b64), Some(content)) = (reply["image_png_base64"].as_str(), result["content"].as_array_mut()) {
                    content.push(json!({"type": "image", "mimeType": "image/png", "data": b64}));
                }
            }
            Ok(result)
        }
        "collect_list" => {
            let (direction, max_flicks, max_items) = compile_collect_list_args(args)?;
            let reply = session.collect_list_bound(&direction, max_flicks, max_items, args["frame"].as_str())?;
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "clipboard_get" => {
            let max_chars = compile_clipboard_get_args(args)?;
            let reply = session.clipboard_get_bound(max_chars, args["frame"].as_str())?;
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "clipboard_set" => {
            let text_val = compile_clipboard_set_args(args)?;
            let reply = session.clipboard_set_bound(&text_val, args["frame"].as_str())?;
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "press_keys" => {
            let keys = compile_press_keys_args(args)?;
            let reply = session.press_keys_bound(&keys, args["see"].as_bool(), args["frame"].as_str())?;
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
#[cfg_attr(not(test), allow(dead_code))]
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

/// Validates and normalizes `wait_for` payload (`appear`/`disappear`/`text_contains`/`settle`,
/// `timeout_ms` `100..=10_000`, `interval_ms` `100..=1_000`, plus legacy `text`/`gone`/`timeout`).
fn compile_wait_for_payload(args: &Value) -> Result<Value, String> {
    let mode = match args.get("mode") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let m = v
                .as_str()
                .map(|s| s.trim().to_ascii_lowercase())
                .ok_or("wait_for mode must be appear, disappear, text_contains, or settle")?;
            if !matches!(m.as_str(), "appear" | "disappear" | "text_contains" | "settle") {
                return Err("wait_for mode must be appear, disappear, text_contains, or settle".into());
            }
            Some(m)
        }
    };
    let text = args["text"]
        .as_str()
        .or_else(|| args["appear"].as_str())
        .or_else(|| args["text_contains"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let gone = args["gone"]
        .as_str()
        .or_else(|| args["disappear"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if mode.as_deref() != Some("settle") && text.is_none() && gone.is_none() {
        return Err("wait_for needs non-empty text, gone, or mode=settle".into());
    }
    let mut out = serde_json::Map::new();
    if let Some(m) = mode {
        out.insert("mode".into(), json!(m));
    }
    if let Some(t) = text {
        out.insert("text".into(), json!(t));
    }
    if let Some(g) = gone {
        out.insert("gone".into(), json!(g));
    }
    if let Some(v) = args.get("timeout_ms").filter(|v| !v.is_null()) {
        let n = v.as_u64().ok_or("wait_for timeout_ms must be a positive integer")?;
        if n == 0 {
            return Err("wait_for timeout_ms must be >= 1".into());
        }
        out.insert("timeout_ms".into(), json!(n.clamp(100, 10_000)));
    } else if let Some(v) = args.get("timeout").filter(|v| !v.is_null()) {
        let raw = v.as_f64().ok_or("wait_for timeout must be a number")?;
        if !raw.is_finite() || raw <= 0.0 {
            return Err("wait_for timeout must be positive".into());
        }
        out.insert("timeout".into(), json!(raw.clamp(0.2, 30.0)));
    } else {
        out.insert("timeout_ms".into(), json!(8_000));
    }
    if let Some(v) = args.get("interval_ms").filter(|v| !v.is_null()) {
        let n = v.as_u64().ok_or("wait_for interval_ms must be a positive integer")?;
        if n == 0 {
            return Err("wait_for interval_ms must be >= 1".into());
        }
        out.insert("interval_ms".into(), json!(n.clamp(100, 1_000)));
    }
    Ok(Value::Object(out))
}

/// Validates `assert_screen` contract (`must_contain`, `must_not_contain`, `expected_app`).
fn compile_assert_screen_args(args: &Value) -> Result<(Vec<String>, Vec<String>, Option<String>), String> {
    let parse_list = |key: &str| -> Result<Vec<String>, String> {
        match args.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(v) => {
                let arr = v.as_array().ok_or_else(|| format!("assert_screen {key} must be an array of strings"))?;
                if arr.len() > 16 {
                    return Err(format!("assert_screen {key} allows at most 16 entries"));
                }
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    let s = item
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| format!("assert_screen {key} entries must be non-empty strings"))?;
                    out.push(s.to_string());
                }
                Ok(out)
            }
        }
    };
    let must_contain = parse_list("must_contain")?;
    let must_not_contain = parse_list("must_not_contain")?;
    let expected_app = args["expected_app"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if must_contain.is_empty() && must_not_contain.is_empty() && expected_app.is_none() {
        return Err("assert_screen needs must_contain, must_not_contain, or expected_app".into());
    }
    Ok((must_contain, must_not_contain, expected_app))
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

/// Validates and clamps `drag` / `swipe` arguments (`duration` clamped to `0.1..=3.0` s).
fn compile_drag_args(args: &Value, is_swipe: bool) -> Result<Value, String> {
    let action = if is_swipe { "swipe" } else { "drag" };
    let mut out = serde_json::Map::new();
    let from = args["from"]
        .as_str()
        .or_else(|| args["target"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let from_xy = args["from_x"]
        .as_i64()
        .or_else(|| args["x"].as_i64())
        .zip(args["from_y"].as_i64().or_else(|| args["y"].as_i64()));
    let to = args["to"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let to_xy = args["to_x"].as_i64().zip(args["to_y"].as_i64());
    let dir = match args.get("direction") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let d = v
                .as_str()
                .map(|s| s.trim().to_ascii_lowercase())
                .ok_or_else(|| format!("{action} direction must be up, down, left, or right"))?;
            if !matches!(d.as_str(), "up" | "down" | "left" | "right") {
                return Err(format!("{action} direction must be up, down, left, or right"));
            }
            Some(d)
        }
    };

    if let Some(f) = from {
        out.insert("from".into(), json!(f));
    } else if let Some((x, y)) = from_xy {
        out.insert("from_x".into(), json!(x));
        out.insert("from_y".into(), json!(y));
    } else if !(is_swipe && dir.is_some()) {
        return Err(format!("{action} needs from (target or from_x/from_y)"));
    }

    if let Some(t) = to {
        out.insert("to".into(), json!(t));
    } else if let Some((x, y)) = to_xy {
        out.insert("to_x".into(), json!(x));
        out.insert("to_y".into(), json!(y));
    } else if let Some(d) = dir {
        out.insert("direction".into(), json!(d));
    } else {
        return Err(format!("{action} needs to (target, to_x/to_y, or direction)"));
    }

    let raw_dur = args.get("duration").or_else(|| args.get("seconds"));
    if let Some(v) = raw_dur.filter(|v| !v.is_null()) {
        let s = v.as_f64().ok_or_else(|| format!("{action} duration must be a number"))?;
        if !s.is_finite() || s <= 0.0 {
            return Err(format!("{action} duration must be positive"));
        }
        out.insert("duration".into(), json!(s.clamp(0.1, 3.0)));
    }
    if is_swipe {
        out.insert("swipe".into(), json!(true));
    }
    Ok(Value::Object(out))
}

/// Validates and clamps `read_value` arguments (`max_chars` in `1..=65536`, default `16384`).
fn compile_read_value_args(args: &Value) -> Result<(Option<String>, Option<(i64, i64)>, u64), String> {
    let target = args["target"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let coords = match (args["x"].as_i64(), args["y"].as_i64()) {
        (Some(x), Some(y)) => Some((x, y)),
        (Some(_), None) | (None, Some(_)) => return Err("read_value needs both x and y".into()),
        (None, None) => None,
    };
    let max_chars = match args.get("max_chars") {
        None | Some(Value::Null) => 16_384,
        Some(v) => {
            let n = v.as_u64().ok_or("read_value max_chars must be a positive integer")?;
            if n == 0 {
                return Err("read_value max_chars must be >= 1".into());
            }
            n.clamp(1, 65_536)
        }
    };
    Ok((target, coords, max_chars))
}

/// Strict fail-closed reverse-DNS bundle identifier validator matching `Acts.isValidReverseDNSBundleID`.
fn is_valid_reverse_dns_bundle_id(raw: &str) -> bool {
    if !(3..=128).contains(&raw.len()) {
        return false;
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return false;
    }
    let parts: Vec<&str> = raw.split('.').collect();
    if parts.len() < 2 {
        return false;
    }
    parts.into_iter().all(|seg| {
        let bytes = seg.as_bytes();
        !bytes.is_empty()
            && bytes[0].is_ascii_alphanumeric()
            && bytes[bytes.len() - 1].is_ascii_alphanumeric()
    })
}

/// Validates strict reverse-DNS `bundle_id` for `open_app`.
fn compile_open_app_args(args: &Value) -> Result<String, String> {
    let raw = args["bundle_id"]
        .as_str()
        .ok_or("open_app needs bundle_id")?;
    if !is_valid_reverse_dns_bundle_id(raw) {
        return Err("open_app rejected invalid reverse-DNS bundle_id".into());
    }
    Ok(raw.to_string())
}

/// Validates and normalizes `form_fill` field list (`1..=12` entries).
fn compile_form_fill_args(args: &Value) -> Result<Vec<Value>, String> {
    let raw = args["fields"].as_array().ok_or("form_fill needs fields")?;
    if raw.is_empty() || raw.len() > 12 {
        return Err("form_fill needs between 1 and 12 fields".into());
    }
    let mut out = Vec::with_capacity(raw.len());
    for (idx, item) in raw.iter().enumerate() {
        let obj = item.as_object().ok_or_else(|| format!("field {} must be an object", idx + 1))?;
        let label = obj
            .get("label")
            .or_else(|| obj.get("target"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("field {} needs non-empty label or target", idx + 1))?;
        let value = obj
            .get("value")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("field {} ({label}) needs string value", idx + 1))?;
        let clear = obj.get("clear").and_then(Value::as_bool).unwrap_or(true);
        out.push(json!({
            "label": label,
            "value": value,
            "clear": clear,
        }));
    }
    Ok(out)
}

/// Validates and clamps `screen_delta` arguments (`max_lines` in `10..=200`, default `80`).
fn compile_screen_delta_args(args: &Value) -> Result<(String, u64), String> {
    let since_frame = args["since_frame"]
        .as_str()
        .or_else(|| args["frame"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or("screen_delta needs non-empty since_frame")?;
    let max_lines = match args.get("max_lines") {
        None | Some(Value::Null) => 80,
        Some(v) => {
            let n = v.as_u64().ok_or("screen_delta max_lines must be a positive integer")?;
            if n == 0 {
                return Err("screen_delta max_lines must be >= 1".into());
            }
            n.clamp(10, 200)
        }
    };
    Ok((since_frame, max_lines))
}

/// Validates and clamps `crop_png` arguments (`target` or positive `[x, y, width, height]`, `padding` `0..=80`).
fn compile_crop_png_args(args: &Value) -> Result<(Option<String>, Option<[i64; 4]>, u64), String> {
    let target = args["target"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let region = match args.get("region") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let arr = v.as_array().ok_or("crop_png region must be [x, y, width, height]")?;
            let nums: Vec<i64> = arr.iter().filter_map(Value::as_i64).collect();
            if nums.len() != 4 || nums[2] <= 0 || nums[3] <= 0 {
                return Err("crop_png region must be [x, y, width, height] with positive width and height".into());
            }
            Some([nums[0], nums[1], nums[2], nums[3]])
        }
    };
    if target.is_none() && region.is_none() {
        return Err("crop_png needs target or region [x, y, width, height]".into());
    }
    let padding = match args.get("padding") {
        None | Some(Value::Null) => 8,
        Some(v) => v.as_u64().ok_or("crop_png padding must be a non-negative integer")?.min(80),
    };
    Ok((target, region, padding))
}

/// Validates and clamps `collect_list` arguments (`direction` `down|up`, `max_flicks` `1..=10`, `max_items` `1..=200`).
fn compile_collect_list_args(args: &Value) -> Result<(String, u64, u64), String> {
    let direction = match args.get("direction") {
        None | Some(Value::Null) => "down".to_string(),
        Some(v) => {
            let d = v
                .as_str()
                .map(|s| s.trim().to_ascii_lowercase())
                .ok_or("collect_list direction must be down or up")?;
            if d != "down" && d != "up" {
                return Err("collect_list direction must be down or up".into());
            }
            d
        }
    };
    let max_flicks = match args.get("max_flicks") {
        None | Some(Value::Null) => 5,
        Some(v) => {
            let n = v.as_u64().ok_or("collect_list max_flicks must be a positive integer")?;
            if n == 0 {
                return Err("collect_list max_flicks must be >= 1".into());
            }
            n.clamp(1, 10)
        }
    };
    let max_items = match args.get("max_items") {
        None | Some(Value::Null) => 80,
        Some(v) => {
            let n = v.as_u64().ok_or("collect_list max_items must be a positive integer")?;
            if n == 0 {
                return Err("collect_list max_items must be >= 1".into());
            }
            n.clamp(1, 200)
        }
    };
    Ok((direction, max_flicks, max_items))
}

/// Validates and clamps `clipboard_get` arguments (`max_chars` in `1..=16384`, default `4096`).
fn compile_clipboard_get_args(args: &Value) -> Result<u64, String> {
    match args.get("max_chars") {
        None | Some(Value::Null) => Ok(4_096),
        Some(v) => {
            let n = v.as_u64().ok_or("clipboard_get max_chars must be a positive integer")?;
            if n == 0 {
                return Err("clipboard_get max_chars must be >= 1".into());
            }
            Ok(n.clamp(1, 16_384))
        }
    }
}

/// Validates bounded non-empty `clipboard_set` text (`1..=16384` chars).
fn compile_clipboard_set_args(args: &Value) -> Result<String, String> {
    let raw = args["text"].as_str().ok_or("clipboard_set needs text")?;
    let chars = raw.chars().count();
    if chars == 0 || chars > 16_384 {
        return Err("clipboard_set text must be between 1 and 16384 characters".into());
    }
    Ok(raw.to_string())
}

/// Validates `press_keys` key action list (`1..=8` allowed desktop-parity actions).
fn compile_press_keys_args(args: &Value) -> Result<Vec<String>, String> {
    let raw: Vec<String> = if let Some(arr) = args["keys"].as_array() {
        arr.iter()
            .map(|v| v.as_str().ok_or_else(|| "press_keys entries must be strings".to_string()).map(str::to_string))
            .collect::<Result<Vec<_>, _>>()?
    } else if let Some(single) = args["key"].as_str() {
        vec![single.to_string()]
    } else {
        return Err("press_keys needs keys array or key string".into());
    };
    if raw.is_empty() || raw.len() > 8 {
        return Err("press_keys needs between 1 and 8 key actions".into());
    }
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let norm = item.trim().to_ascii_lowercase();
        if !matches!(
            norm.as_str(),
            "select_all" | "copy" | "paste" | "cut" | "undo" | "redo" | "return" | "tab" | "escape" | "backspace"
        ) {
            return Err(format!("press_keys unsupported key action {item}"));
        }
        out.push(norm);
    }
    Ok(out)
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

    #[test]
    fn drag_swipe_and_read_value_validate_bounds_and_preserve_single_tool() {
        let tools = answer(&json!({"id": 13, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        for name in ["drag", "swipe", "read_value"] {
            assert!(actions.iter().any(|v| v == name), "missing action {name}");
        }

        let drag_ok = compile_drag_args(&json!({"from": "#3", "to": "#9", "duration": 9.5}), false).unwrap();
        assert_eq!(drag_ok["from"], "#3");
        assert_eq!(drag_ok["to"], "#9");
        assert_eq!(drag_ok["duration"], 3.0);

        let drag_min = compile_drag_args(&json!({"from_x": 10, "from_y": 20, "to_x": 100, "to_y": 200, "duration": 0.02}), false).unwrap();
        assert_eq!(drag_min["duration"], 0.1);
        assert!(compile_drag_args(&json!({"from": "#3", "to": "#9", "duration": 0.0}), false).is_err());
        assert!(compile_drag_args(&json!({"from": "#3"}), false).is_err());
        assert!(compile_drag_args(&json!({"direction": "left"}), false).is_err());

        let swipe_dir = compile_drag_args(&json!({"direction": "LEFT", "seconds": 0.25}), true).unwrap();
        assert_eq!(swipe_dir["direction"], "left");
        assert_eq!(swipe_dir["duration"], 0.25);
        assert_eq!(swipe_dir["swipe"], true);
        assert!(compile_drag_args(&json!({"direction": "diagonal"}), true).is_err());

        let (rv_t, rv_xy, rv_max) = compile_read_value_args(&json!({"target": "  #5 ", "max_chars": 999_999})).unwrap();
        assert_eq!(rv_t.as_deref(), Some("#5"));
        assert_eq!(rv_xy, None);
        assert_eq!(rv_max, 65_536);

        let (rv_focus, rv_focus_xy, rv_def) = compile_read_value_args(&json!({})).unwrap();
        assert_eq!(rv_focus, None);
        assert_eq!(rv_focus_xy, None);
        assert_eq!(rv_def, 16_384);
        assert!(compile_read_value_args(&json!({"max_chars": 0})).is_err());
        assert!(compile_read_value_args(&json!({"x": 40})).is_err());
    }

    #[test]
    fn nav_actions_validate_reverse_dns_and_preserve_single_tool() {
        let tools = answer(&json!({"id": 14, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        for name in ["home", "edge_back", "open_app"] {
            assert!(actions.iter().any(|v| v == name), "missing action {name}");
        }

        assert_eq!(compile_open_app_args(&json!({"bundle_id": "com.apple.Preferences"})).unwrap(), "com.apple.Preferences");
        assert_eq!(compile_open_app_args(&json!({"bundle_id": "app.circuitpaw.PilotRemote"})).unwrap(), "app.circuitpaw.PilotRemote");
        assert_eq!(compile_open_app_args(&json!({"bundle_id": "test.pilot.ClockTest-1"})).unwrap(), "test.pilot.ClockTest-1");

        for bad in [
            "",
            "Safari",
            ".com.apple",
            "com.apple.",
            "com..apple",
            "com.apple/bad",
            "com.apple\\bad",
            "com.apple bad",
            "com.apple.app\nnext",
            "https://example.com",
            "com.-bad.app",
        ] {
            assert!(compile_open_app_args(&json!({"bundle_id": bad})).is_err(), "must reject {bad:?}");
        }
        assert!(compile_open_app_args(&json!({})).is_err());
    }

    #[test]
    fn form_fill_and_screen_delta_validate_bounds_and_preserve_single_tool() {
        let tools = answer(&json!({"id": 15, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        for name in ["form_fill", "screen_delta"] {
            assert!(actions.iter().any(|v| v == name), "missing action {name}");
        }

        let ff = compile_form_fill_args(&json!({
            "fields": [
                {"label": "  Email  ", "value": "team@example.com"},
                {"target": "#4", "value": "Notes", "clear": false}
            ]
        })).unwrap();
        assert_eq!(ff.len(), 2);
        assert_eq!(ff[0]["label"], "Email");
        assert_eq!(ff[0]["clear"], true);
        assert_eq!(ff[1]["label"], "#4");
        assert_eq!(ff[1]["clear"], false);

        assert!(compile_form_fill_args(&json!({"fields": []})).is_err());
        let too_many: Vec<Value> = (0..13).map(|i| json!({"label": format!("F{i}"), "value": "x"})).collect();
        assert!(compile_form_fill_args(&json!({"fields": too_many})).is_err());
        assert!(compile_form_fill_args(&json!({"fields": [{"label": "   ", "value": "x"}]})).is_err());
        assert!(compile_form_fill_args(&json!({"fields": [{"label": "Name"}]})).is_err());

        let (sf, ml) = compile_screen_delta_args(&json!({"since_frame": "  6708e328  ", "max_lines": 500})).unwrap();
        assert_eq!(sf, "6708e328");
        assert_eq!(ml, 200);
        let (sf2, ml2) = compile_screen_delta_args(&json!({"since_frame": "6708e328", "max_lines": 2})).unwrap();
        assert_eq!(sf2, "6708e328");
        assert_eq!(ml2, 10);
        assert!(compile_screen_delta_args(&json!({})).is_err());
        assert!(compile_screen_delta_args(&json!({"since_frame": "6708e328", "max_lines": 0})).is_err());
    }

    #[test]
    fn crop_png_and_collect_list_validate_bounds_and_preserve_single_tool() {
        let tools = answer(&json!({"id": 16, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        for name in ["crop_png", "collect_list"] {
            assert!(actions.iter().any(|v| v == name), "missing action {name}");
        }

        let (ct, cr, cp) = compile_crop_png_args(&json!({"target": "  Next  ", "padding": 250})).unwrap();
        assert_eq!(ct.as_deref(), Some("Next"));
        assert_eq!(cr, None);
        assert_eq!(cp, 80);

        let (ct2, cr2, cp2) = compile_crop_png_args(&json!({"region": [10, 20, 200, 120]})).unwrap();
        assert_eq!(ct2, None);
        assert_eq!(cr2, Some([10, 20, 200, 120]));
        assert_eq!(cp2, 8);

        assert!(compile_crop_png_args(&json!({})).is_err());
        assert!(compile_crop_png_args(&json!({"region": [10, 20, 0, 50]})).is_err());
        assert!(compile_crop_png_args(&json!({"region": [10, 20, 50]})).is_err());
        assert!(compile_crop_png_args(&json!({"target": "Next", "padding": -4})).is_err());

        let (cd, cf, ci) = compile_collect_list_args(&json!({})).unwrap();
        assert_eq!(cd, "down");
        assert_eq!(cf, 5);
        assert_eq!(ci, 80);

        let (cd2, cf2, ci2) = compile_collect_list_args(&json!({"direction": "UP", "max_flicks": 99, "max_items": 500})).unwrap();
        assert_eq!(cd2, "up");
        assert_eq!(cf2, 10);
        assert_eq!(ci2, 200);

        assert!(compile_collect_list_args(&json!({"direction": "left"})).is_err());
        assert!(compile_collect_list_args(&json!({"max_flicks": 0})).is_err());
        assert!(compile_collect_list_args(&json!({"max_items": 0})).is_err());
    }

    #[test]
    fn clipboard_and_press_keys_validate_bounds_and_preserve_single_tool() {
        let tools = answer(&json!({"id": 17, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        for name in ["clipboard_get", "clipboard_set", "press_keys"] {
            assert!(actions.iter().any(|v| v == name), "missing action {name}");
        }

        assert_eq!(compile_clipboard_get_args(&json!({})).unwrap(), 4_096);
        assert_eq!(compile_clipboard_get_args(&json!({"max_chars": 99_999})).unwrap(), 16_384);
        assert!(compile_clipboard_get_args(&json!({"max_chars": 0})).is_err());

        assert_eq!(compile_clipboard_set_args(&json!({"text": "hello duo"})).unwrap(), "hello duo");
        assert!(compile_clipboard_set_args(&json!({"text": ""})).is_err());
        assert!(compile_clipboard_set_args(&json!({"text": "x".repeat(16_385)})).is_err());

        assert_eq!(
            compile_press_keys_args(&json!({"keys": [" SELECT_ALL ", "Copy", "backspace", "paste"]})).unwrap(),
            vec!["select_all", "copy", "backspace", "paste"]
        );
        assert_eq!(compile_press_keys_args(&json!({"key": "Undo"})).unwrap(), vec!["undo"]);
        assert!(compile_press_keys_args(&json!({"keys": []})).is_err());
        assert!(compile_press_keys_args(&json!({"keys": ["cmd_q"]})).is_err());
        let too_many: Vec<Value> = (0..9).map(|_| json!("tab")).collect();
        assert!(compile_press_keys_args(&json!({"keys": too_many})).is_err());
    }

    #[test]
    fn wait_for_v2_and_assert_screen_validate_bounds_and_preserve_single_tool() {
        let tools = answer(&json!({"id": 18, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        for name in ["wait_for", "assert_screen"] {
            assert!(actions.iter().any(|v| v == name), "missing action {name}");
        }

        let wf_settle = compile_wait_for_payload(&json!({"mode": "settle", "timeout_ms": 99_999, "interval_ms": 50})).unwrap();
        assert_eq!(wf_settle["mode"], "settle");
        assert_eq!(wf_settle["timeout_ms"], 10_000);
        assert_eq!(wf_settle["interval_ms"], 100);

        let wf_tc = compile_wait_for_payload(&json!({"mode": "text_contains", "text": "Saved", "timeout_ms": 20, "interval_ms": 5_000})).unwrap();
        assert_eq!(wf_tc["timeout_ms"], 100);
        assert_eq!(wf_tc["interval_ms"], 1_000);
        assert!(compile_wait_for_payload(&json!({"mode": "bogus", "text": "x"})).is_err());
        assert!(compile_wait_for_payload(&json!({"timeout_ms": 0, "mode": "settle"})).is_err());

        let (mc, mnc, app) = compile_assert_screen_args(&json!({
            "must_contain": ["Page one", "Next"],
            "must_not_contain": ["Error"],
            "expected_app": "test.pilot.ClockTest"
        })).unwrap();
        assert_eq!(mc, vec!["Page one", "Next"]);
        assert_eq!(mnc, vec!["Error"]);
        assert_eq!(app.as_deref(), Some("test.pilot.ClockTest"));
        assert!(compile_assert_screen_args(&json!({})).is_err());
        let too_many: Vec<Value> = (0..17).map(|i| json!(format!("item-{i}"))).collect();
        assert!(compile_assert_screen_args(&json!({"must_contain": too_many})).is_err());
    }
}
