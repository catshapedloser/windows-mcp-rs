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
    props.insert("action".into(), json!({"type": "string", "enum": ["look", "find", "find_element", "gesture", "app_state", "read_alerts", "dismiss_alert", "read_controls", "set_control", "device_metrics", "press_hardware", "set_picker", "list_links", "act", "batch", "focused_input", "form_fill", "screen_delta", "crop_png", "collect_list", "clipboard_get", "clipboard_set", "press_keys", "wait_for", "assert_screen", "open_url", "read_table", "scroll_to", "double_tap", "long_press", "drag", "swipe", "read_value", "home", "edge_back", "open_app", "screenshot", "strip", "replay", "watch", "apps", "status", "annotate", "annotate_clear"]}));
    props.insert("value".into(), json!({"description": "for set_control (switch/slider/segmented/stepper) or set_picker (target UIPickerView wheel value)"}));
    props.insert("wheel_index".into(), json!({"type": "integer", "description": "for set_picker: optional 0-based picker wheel index (0..8, default 0)"}));
    props.insert("control_action".into(), json!({"type": "string", "enum": ["increment", "decrement"], "description": "for set_control on stepper: increment or decrement"}));
    props.insert("button".into(), json!({"type": "string", "description": "for dismiss_alert (exact non-destructive button label) or press_hardware (allowlisted: volume_up, volume_down, home, app_switcher)"}));
    props.insert("role".into(), json!({"type": "string", "description": "for find_element: optional UI role/kind filter (e.g. button, textfield, cell)"}));
    props.insert("identifier".into(), json!({"type": "string", "description": "for find_element: optional accessibilityIdentifier or label filter"}));
    props.insert("auto_scroll".into(), json!({"type": "integer", "description": "for find_element: bounded auto-scroll flicks to locate off-screen items (0..5, default 0)"}));
    props.insert("max_matches".into(), json!({"type": "integer", "description": "for find_element: max matching elements to return (1..20, default 10)"}));
    props.insert("gesture".into(), json!({"type": "string", "enum": ["double_tap", "long_press", "pinch"], "description": "for gesture: precision gesture type"}));
    props.insert("element_id".into(), json!({"type": "integer", "description": "for gesture: target element numeric id from outline/find_element"}));
    props.insert("duration_ms".into(), json!({"type": "integer", "description": "for gesture long_press: press duration in milliseconds (200..3000, default 800)"}));
    props.insert("scale".into(), json!({"type": "number", "description": "for gesture pinch: pinch scale factor (0.25..4.0, default 2.0)"}));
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
    props.insert("url".into(), json!({"type": "string", "description": "for open_url: public https:// URL or explicit safe app deep-link scheme"}));
    props.insert("max_rows".into(), json!({"type": "integer", "description": "for read_table: maximum structured table/list rows to return (1..100, default 50)"}));
    props.insert("tag".into(), json!({"type": "string", "description": "for annotate_clear: only marks with this tag"}));
    props.insert("lines".into(), json!({"type": "array", "items": {"type": "string"}, "description": "for act"}));
    props.insert("steps".into(), json!({"type": "array", "items": {"type": "object"}, "description": "for batch: 1..16 structured sub-verb steps (tap, type, press_keys, wait_for, scroll, swipe, read_value, assert_screen, screen_delta, home, edge_back, wait, key, expect, gone; recursive batch blocked)"}));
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
        "open_url" => {
            let url = compile_open_url_args(args)?;
            let reply = session.open_url_bound(&url, args["frame"].as_str())?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "read_table" => {
            let max_rows = compile_read_table_args(args)?;
            let reply = session.read_table_bound(max_rows, args["frame"].as_str())?;
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "focused_input" => {
            let reply = session.focused_input_bound(args["frame"].as_str())?;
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
        "find_element" => {
            let payload = compile_find_element_payload(args)?;
            let reply = session.find_element_payload(&payload)?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "gesture" => {
            let payload = compile_gesture_payload(args)?;
            let reply = session.gesture_payload(&payload, args["see"].as_bool())?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            if let (Some(picture), Some(content)) = (reply["see"].as_str(), result["content"].as_array_mut()) {
                content.push(json!({"type": "image", "mimeType": "image/jpeg", "data": picture}));
            }
            Ok(result)
        }
        "app_state" => {
            let bundle_id = compile_app_state_args(args)?;
            let reply = session.app_state(&bundle_id)?;
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "read_alerts" => {
            let reply = session.read_alerts_bound(args["frame"].as_str())?;
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "dismiss_alert" => {
            let button = compile_dismiss_alert_args(args)?;
            let reply = session.dismiss_alert_bound(&button, args["frame"].as_str())?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "read_controls" => {
            let reply = session.read_controls_bound(args["frame"].as_str())?;
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "set_control" => {
            let payload = compile_set_control_payload(args)?;
            let reply = session.set_control_payload(&payload)?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "device_metrics" => {
            let reply = session.device_metrics_bound(args["frame"].as_str())?;
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "press_hardware" => {
            let button = compile_press_hardware_args(args)?;
            let reply = session.press_hardware_bound(&button, args["frame"].as_str())?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "set_picker" => {
            let payload = compile_set_picker_payload(args)?;
            let reply = session.set_picker_payload(&payload)?;
            handed.acted(&reply);
            let mut result = text(told(&reply));
            result["isError"] = json!(reply["ok"] != true);
            Ok(result)
        }
        "list_links" => {
            let max_items = compile_list_links_args(args)?;
            let reply = session.list_links_bound(max_items, args["frame"].as_str())?;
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

/// Validates and normalizes structured `batch` steps (`1..=16`, blocking recursive `batch` & unknown ops).
fn compile_batch_steps(args: &Value) -> Result<Vec<Value>, String> {
    let raw = args["steps"].as_array().ok_or("batch needs steps")?;
    if raw.is_empty() || raw.len() > 16 {
        return Err("batch needs between 1 and 16 steps".into());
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
        if op == "batch" {
            return Err(format!("step {} recursive batch is forbidden", idx + 1));
        }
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
            "press_keys" => {
                let keys = compile_press_keys_args(item)?;
                norm.insert("keys".into(), json!(keys));
            }
            "wait_for" => {
                let wf = compile_wait_for_payload(item)?;
                if let Some(map) = wf.as_object() {
                    for (k, v) in map {
                        norm.insert(k.clone(), v.clone());
                    }
                }
            }
            "swipe" => {
                let sw = compile_drag_args(item, true)?;
                if let Some(map) = sw.as_object() {
                    for (k, v) in map {
                        norm.insert(k.clone(), v.clone());
                    }
                }
            }
            "read_value" => {
                let (target, coords, max_chars) = compile_read_value_args(item)?;
                norm.insert("max_chars".into(), json!(max_chars));
                if let Some(t) = target { norm.insert("target".into(), json!(t)); }
                if let Some((x, y)) = coords { norm.insert("x".into(), json!(x)); norm.insert("y".into(), json!(y)); }
            }
            "assert_screen" => {
                let (mc, mnc, app) = compile_assert_screen_args(item)?;
                norm.insert("must_contain".into(), json!(mc));
                norm.insert("must_not_contain".into(), json!(mnc));
                if let Some(a) = app { norm.insert("expected_app".into(), json!(a)); }
            }
            "screen_delta" => {
                if let Some(sf) = obj.get("since_frame").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    norm.insert("since_frame".into(), json!(sf));
                }
                if let Some(ml) = obj.get("max_lines").and_then(Value::as_u64) {
                    norm.insert("max_lines".into(), json!(ml.clamp(10, 200)));
                }
            }
            "home" | "edge_back" => {}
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

fn is_blocked_ipv4_octets(o0: u8, o1: u8) -> bool {
    o0 == 0
        || o0 == 10
        || o0 == 127
        || o0 >= 224
        || (o0 == 169 && o1 == 254)
        || (o0 == 172 && (16..=31).contains(&o1))
        || (o0 == 192 && o1 == 168)
        || (o0 == 100 && (64..=127).contains(&o1))
}

fn parse_ipv4_part(part: &str) -> Option<u32> {
    if part.is_empty() {
        return None;
    }
    if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
        return u32::from_str_radix(hex, 16).ok();
    }
    if part.len() > 1 && part.starts_with('0') {
        return u32::from_str_radix(&part[1..], 8).ok();
    }
    part.parse::<u32>().ok()
}

fn is_blocked_numeric_ipv4_host(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').collect();
    if !(1..=4).contains(&parts.len()) {
        return false;
    }
    let mut nums = Vec::with_capacity(parts.len());
    for p in parts {
        let Some(v) = parse_ipv4_part(p) else { return false };
        nums.push(v);
    }
    let addr: u32 = match nums.as_slice() {
        [a] => *a,
        [a, b] => {
            if *a > 0xff || *b > 0xff_ffff { return true; }
            (*a << 24) | *b
        }
        [a, b, c] => {
            if *a > 0xff || *b > 0xff || *c > 0xffff { return true; }
            (*a << 24) | (*b << 16) | *c
        }
        [a, b, c, d] => {
            if *a > 0xff || *b > 0xff || *c > 0xff || *d > 0xff { return true; }
            (*a << 24) | (*b << 16) | (*c << 8) | *d
        }
        _ => return true,
    };
    is_blocked_ipv4_octets(((addr >> 24) & 0xff) as u8, ((addr >> 16) & 0xff) as u8)
}

fn is_blocked_ipv6_literal(inner: &str) -> bool {
    if inner.is_empty() || inner.contains('%') {
        return true;
    }
    let Ok(addr) = inner.parse::<std::net::Ipv6Addr>() else {
        return true;
    };
    let b = addr.octets();
    if addr.is_unspecified() || addr.is_loopback() || addr.is_multicast() {
        return true;
    }
    if b[0] == 0xfe && (b[1] & 0xc0) == 0x80 {
        return true;
    }
    if (b[0] & 0xfe) == 0xfc {
        return true;
    }
    if let Some(v4) = addr.to_ipv4_mapped() {
        let o = v4.octets();
        return is_blocked_ipv4_octets(o[0], o[1]);
    }
    if b[0..12].iter().all(|&x| x == 0) {
        return is_blocked_ipv4_octets(b[12], b[13]);
    }
    false
}

/// Fail-closed URL validator for `open_url` matching `Acts.validateSafeOpenURL`.
fn compile_open_url_args(args: &Value) -> Result<String, String> {
    const SAFE_APP_SCHEMES: &[&str] = &[
        "shortcuts", "calshow", "mobilenotes", "music", "podcasts",
        "maps", "weather", "x-apple-reminderkit", "photos-redirect",
        "applenews", "books", "clock-alarm", "clock-timer", "pilotremote",
    ];
    let raw = args["url"].as_str().map(str::trim).ok_or("open_url needs url")?;
    if raw.is_empty() || raw.len() > 2_048 || raw.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err("open_url rejected invalid url".into());
    }
    let Some((scheme_raw, after)) = raw.split_once(':') else {
        return Err("open_url rejected url without scheme".into());
    };
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme == "https" {
        let Some(rest) = after.strip_prefix("//") else {
            return Err("open_url rejected malformed https url".into());
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() || authority.contains('@') {
            return Err("open_url rejected authority with userinfo or empty host".into());
        }
        if let Some(after_open) = authority.strip_prefix('[') {
            let Some((inner, tail)) = after_open.split_once(']') else {
                return Err("open_url rejected malformed IPv6 bracket".into());
            };
            if !tail.is_empty() {
                let port_ok = tail.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()).is_some_and(|p| p > 0);
                if !port_ok {
                    return Err("open_url rejected invalid IPv6 port".into());
                }
            }
            if is_blocked_ipv6_literal(inner) {
                return Err("open_url rejected private, loopback, or metadata IPv6 host".into());
            }
        } else {
            let (host_raw, port_raw) = match authority.split_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (authority, None),
            };
            if let Some(p) = port_raw {
                if !p.parse::<u16>().ok().is_some_and(|n| n > 0) {
                    return Err("open_url rejected invalid port".into());
                }
            }
            let host = host_raw.to_ascii_lowercase();
            if host.is_empty()
                || host == "localhost"
                || host.ends_with(".localhost")
                || host.ends_with(".local")
                || host.ends_with(".internal")
                || host.ends_with(".ts.net")
                || host.starts_with('.')
                || host.ends_with('.')
                || host.contains("..")
                || is_blocked_numeric_ipv4_host(&host)
                || !host.contains('.')
            {
                return Err("open_url rejected private, loopback, or metadata host".into());
            }
        }
        return Ok(raw.to_string());
    }
    if SAFE_APP_SCHEMES.contains(&scheme.as_str()) {
        return Ok(raw.to_string());
    }
    Err(format!("open_url rejected unsafe scheme {scheme}"))
}

/// Validates and clamps `read_table` arguments (`max_rows` in `1..=100`, default `50`).
fn compile_read_table_args(args: &Value) -> Result<u64, String> {
    match args.get("max_rows") {
        None | Some(Value::Null) => Ok(50),
        Some(v) => {
            let n = v.as_u64().ok_or("read_table max_rows must be a positive integer")?;
            if n == 0 {
                return Err("read_table max_rows must be >= 1".into());
            }
            Ok(n.clamp(1, 100))
        }
    }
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

/// Validates and normalizes `find_element` arguments (`auto_scroll` `0..=5`, `max_matches` `1..=20`).
fn compile_find_element_payload(args: &Value) -> Result<Value, String> {
    let query = args["query"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let role = args["role"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let identifier = args["identifier"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if query.is_none() && role.is_none() && identifier.is_none() {
        return Err("find_element needs at least one of query, role, or identifier".into());
    }
    let auto_scroll = match args.get("auto_scroll") {
        None | Some(Value::Null) => 0u64,
        Some(v) => {
            let n = v.as_u64().ok_or("find_element auto_scroll must be an integer 0..5")?;
            if n > 5 {
                return Err("find_element auto_scroll must be between 0 and 5".into());
            }
            n
        }
    };
    let max_matches = match args.get("max_matches") {
        None | Some(Value::Null) => 10u64,
        Some(v) => {
            let n = v.as_u64().ok_or("find_element max_matches must be an integer 1..20")?;
            if n == 0 {
                return Err("find_element max_matches must be >= 1".into());
            }
            n.clamp(1, 20)
        }
    };
    let direction = match args["direction"].as_str() {
        None => "down".to_string(),
        Some(raw) => {
            let d = raw.trim().to_ascii_lowercase();
            if d == "down" || d == "up" {
                d
            } else {
                return Err("find_element direction must be down or up".into());
            }
        }
    };
    let mut out = serde_json::Map::new();
    if let Some(q) = query { out.insert("query".into(), json!(q)); }
    if let Some(r) = role { out.insert("role".into(), json!(r)); }
    if let Some(id) = identifier { out.insert("identifier".into(), json!(id)); }
    out.insert("auto_scroll".into(), json!(auto_scroll));
    out.insert("max_matches".into(), json!(max_matches));
    out.insert("direction".into(), json!(direction));
    if let Some(f) = args["frame"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        out.insert("frame".into(), json!(f));
    }
    Ok(Value::Object(out))
}

/// Validates precision `gesture` arguments (`double_tap`, `long_press` `200..=3000` ms, `pinch` `0.25..=4.0`).
fn compile_gesture_payload(args: &Value) -> Result<Value, String> {
    let gesture = args["gesture"]
        .as_str()
        .map(|s| s.trim().to_ascii_lowercase())
        .ok_or("gesture needs gesture (double_tap, long_press, or pinch)")?;
    if !matches!(gesture.as_str(), "double_tap" | "long_press" | "pinch") {
        return Err("gesture must be double_tap, long_press, or pinch".into());
    }
    let element_id = match args.get("element_id") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let n = v.as_i64().ok_or("gesture element_id must be a positive integer")?;
            if n <= 0 {
                return Err("gesture element_id must be positive".into());
            }
            Some(n)
        }
    };
    let target = args["target"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let coords = match (args["x"].as_i64(), args["y"].as_i64()) {
        (Some(x), Some(y)) => Some((x, y)),
        (Some(_), None) | (None, Some(_)) => return Err("gesture needs both x and y".into()),
        (None, None) => None,
    };
    if gesture != "pinch" && element_id.is_none() && target.is_none() && coords.is_none() {
        return Err(format!("{gesture} needs element_id, target, or x/y"));
    }
    let mut out = serde_json::Map::new();
    out.insert("gesture".into(), json!(gesture));
    if let Some(eid) = element_id { out.insert("element_id".into(), json!(eid)); }
    if let Some(t) = target { out.insert("target".into(), json!(t)); }
    if let Some((x, y)) = coords {
        out.insert("x".into(), json!(x));
        out.insert("y".into(), json!(y));
    }
    if gesture == "long_press" {
        let dur = match args.get("duration_ms") {
            None | Some(Value::Null) => 800u64,
            Some(v) => {
                let d = v.as_u64().ok_or("long_press duration_ms must be an integer 200..3000")?;
                if !(200..=3_000).contains(&d) {
                    return Err("long_press duration_ms must be between 200 and 3000".into());
                }
                d
            }
        };
        out.insert("duration_ms".into(), json!(dur));
    }
    if gesture == "pinch" {
        let scale = match args.get("scale") {
            None | Some(Value::Null) => 2.0f64,
            Some(v) => {
                let s = v.as_f64().ok_or("pinch scale must be a number 0.25..4.0")?;
                if !s.is_finite() || !(0.25..=4.0).contains(&s) {
                    return Err("pinch scale must be between 0.25 and 4.0".into());
                }
                s
            }
        };
        out.insert("scale".into(), json!(scale));
    }
    if let Some(f) = args["frame"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        out.insert("frame".into(), json!(f));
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

/// Validates strict reverse-DNS `bundle_id` for `app_state`.
fn compile_app_state_args(args: &Value) -> Result<String, String> {
    let raw = args["bundle_id"]
        .as_str()
        .ok_or("app_state needs bundle_id")?;
    if !is_valid_reverse_dns_bundle_id(raw) {
        return Err("app_state rejected invalid reverse-DNS bundle_id".into());
    }
    Ok(raw.to_string())
}

/// Fail-closed destructive alert button classifier matching Runner `Acts.isDestructiveAlertButton`.
fn is_destructive_alert_label(raw: &str) -> bool {
    let low = raw.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    let phrases = [
        "sign out",
        "log out",
        "allow always",
        "always allow",
        "send money",
        "confirm payment",
    ];
    if phrases.iter().any(|p| low.contains(p)) {
        return true;
    }
    let words: Vec<&str> = low
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let blocked_words = [
        "delete",
        "erase",
        "reset",
        "remove",
        "signout",
        "logout",
        "pay",
        "buy",
        "purchase",
        "wipe",
        "format",
        "destroy",
        "permanently",
        "revoke",
        "deactivate",
        "transfer",
        "subscribe",
    ];
    words.iter().any(|w| blocked_words.contains(w))
}

/// Validates explicit non-destructive button label for `dismiss_alert`.
fn compile_dismiss_alert_args(args: &Value) -> Result<String, String> {
    let raw = args["button"]
        .as_str()
        .or_else(|| args["label"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("dismiss_alert needs an explicit non-empty button label")?;
    if raw.len() > 120 {
        return Err("dismiss_alert button label is too long".into());
    }
    if is_destructive_alert_label(raw) {
        return Err(format!("destructive_alert_blocked: refusing destructive button \"{raw}\""));
    }
    Ok(raw.to_string())
}

/// Fail-closed sensitive control classifier matching Runner `Acts.isSensitiveControlLabel`.
fn is_sensitive_control_label(raw: &str) -> bool {
    let low = raw.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    let phrases = [
        "face id",
        "touch id",
        "two-factor",
        "two factor",
        "apple pay",
        "credit card",
        "sign out",
        "log out",
    ];
    if phrases.iter().any(|p| low.contains(p)) {
        return true;
    }
    let words: Vec<&str> = low
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let blocked = [
        "passcode",
        "password",
        "erase",
        "reset",
        "wallet",
        "payment",
        "pay",
        "2fa",
        "privacy",
        "location",
        "biometric",
        "keychain",
        "security",
        "autofill",
        "bank",
    ];
    words.iter().any(|w| blocked.contains(w))
}

/// Validates semantic `set_control` arguments (slider `0.0..=1.0`, stepper `increment`/`decrement`,
/// sensitive control refusal fail-closed).
fn compile_set_control_payload(args: &Value) -> Result<Value, String> {
    let element_id = match args.get("element_id") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let n = v.as_i64().ok_or("set_control element_id must be a positive integer")?;
            if n <= 0 {
                return Err("set_control element_id must be positive".into());
            }
            Some(n)
        }
    };
    let target = args["target"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if element_id.is_none() && target.is_none() {
        return Err("set_control needs element_id or target".into());
    }
    if let Some(ref t) = target {
        if is_sensitive_control_label(t) {
            return Err(format!("sensitive_control_blocked: refusing sensitive control \"{t}\""));
        }
    }
    let control_action = match args.get("control_action").or_else(|| args.get("stepper_action")) {
        None | Some(Value::Null) => None,
        Some(v) => {
            let a = v
                .as_str()
                .map(|s| s.trim().to_ascii_lowercase())
                .ok_or("control_action must be increment or decrement")?;
            if a != "increment" && a != "decrement" {
                return Err("control_action must be increment or decrement".into());
            }
            Some(a)
        }
    };
    let val = args.get("value").filter(|v| !v.is_null());
    if val.is_none() && control_action.is_none() {
        return Err("set_control needs value or control_action".into());
    }
    if let Some(Value::Number(num)) = val {
        let d = num.as_f64().ok_or("slider value must be finite in 0.0..1.0")?;
        if !d.is_finite() || !(0.0..=1.0).contains(&d) {
            return Err("slider value must be finite in 0.0..1.0".into());
        }
    }
    let mut out = serde_json::Map::new();
    if let Some(eid) = element_id { out.insert("element_id".into(), json!(eid)); }
    if let Some(t) = target { out.insert("target".into(), json!(t)); }
    if let Some(v) = val { out.insert("value".into(), v.clone()); }
    if let Some(a) = control_action { out.insert("control_action".into(), json!(a)); }
    if let Some(f) = args["frame"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        out.insert("frame".into(), json!(f));
    }
    Ok(Value::Object(out))
}

/// Strictly bounded hardware button allowlist matching Runner `Acts.allowedHardwareButtons`.
/// Refuses lockout, destructive, and unknown buttons fail-closed (`unsafe_hardware_blocked`).
fn compile_press_hardware_args(args: &Value) -> Result<String, String> {
    let raw = args["button"]
        .as_str()
        .or_else(|| args["hardware_button"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("unsafe_hardware_blocked: press_hardware requires allowlisted button (volume_up, volume_down, home, app_switcher)")?;
    let norm = raw.to_ascii_lowercase();
    match norm.as_str() {
        "volume_up" | "volume_down" | "home" | "app_switcher" => Ok(norm),
        _ => Err(format!("unsafe_hardware_blocked: refusing disallowed hardware button \"{norm}\"")),
    }
}

/// Fail-closed sensitive picker classifier matching Runner `Acts.isSensitivePickerLabel`.
fn is_sensitive_picker_label(raw: &str) -> bool {
    if is_sensitive_control_label(raw) {
        return true;
    }
    let low = raw.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    let phrases = ["security code", "verification code", "pin code", "pass code", "card number"];
    if phrases.iter().any(|p| low.contains(p)) {
        return true;
    }
    let words: Vec<&str> = low
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let blocked = ["pin", "cvv", "cvc", "ssn", "otp", "secret", "token", "credential"];
    words.iter().any(|w| blocked.contains(w))
}

/// Validates `set_picker` payload (non-empty value, bounded `wheel_index` `0..=8`,
/// sensitive picker target refused fail-closed).
fn compile_set_picker_payload(args: &Value) -> Result<Value, String> {
    let val = args["value"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("set_picker requires a non-empty string value")?;
    if val.len() > 160 {
        return Err("set_picker value must be <= 160 chars".into());
    }
    let target = args["target"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(ref t) = target {
        if is_sensitive_picker_label(t) {
            return Err(format!("sensitive_control_blocked: refusing sensitive picker \"{t}\""));
        }
    }
    let wheel_index = match args.get("wheel_index") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let idx = v.as_u64().ok_or("set_picker wheel_index must be an integer 0..8")?;
            if idx > 8 {
                return Err("set_picker wheel_index must be between 0 and 8".into());
            }
            Some(idx)
        }
    };
    let element_id = match args.get("element_id") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let eid = v.as_i64().ok_or("set_picker element_id must be a positive integer")?;
            if eid <= 0 {
                return Err("set_picker element_id must be positive".into());
            }
            Some(eid)
        }
    };
    let mut out = serde_json::Map::new();
    out.insert("value".into(), json!(val));
    if let Some(idx) = wheel_index { out.insert("wheel_index".into(), json!(idx)); }
    if let Some(eid) = element_id { out.insert("element_id".into(), json!(eid)); }
    if let Some(t) = target { out.insert("target".into(), json!(t)); }
    if let Some(f) = args["frame"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        out.insert("frame".into(), json!(f));
    }
    Ok(Value::Object(out))
}

/// Validates and clamps `list_links` `max_items` (`1..=100`, default `50`).
fn compile_list_links_args(args: &Value) -> Result<u64, String> {
    match args.get("max_items") {
        None | Some(Value::Null) => Ok(50),
        Some(v) => {
            let n = v.as_u64().ok_or("list_links max_items must be an integer 1..100")?;
            if n == 0 {
                return Err("list_links max_items must be >= 1".into());
            }
            Ok(n.clamp(1, 100))
        }
    }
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

    #[test]
    fn open_url_and_read_table_validate_ssrf_and_preserve_single_tool() {
        let tools = answer(&json!({"id": 19, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        for name in ["open_url", "read_table"] {
            assert!(actions.iter().any(|v| v == name), "missing action {name}");
        }

        assert_eq!(compile_open_url_args(&json!({"url": "https://example.com/docs"})).unwrap(), "https://example.com/docs");
        assert_eq!(compile_open_url_args(&json!({"url": "shortcuts://run-shortcut?name=Morning"})).unwrap(), "shortcuts://run-shortcut?name=Morning");
        assert_eq!(compile_open_url_args(&json!({"url": "maps://?q=Seattle"})).unwrap(), "maps://?q=Seattle");

        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<h1>x</h1>",
            "tel:+15551234567",
            "sms:+15551234567",
            "facetime://user@example.com",
            "mailto:test@example.com",
            "itms-services://?action=download-manifest",
            "http://example.com/",
            "https://localhost/admin",
            "https://127.0.0.1/status",
            "https://169.254.169.254/latest/meta-data",
            "https://0x7f000001/",
            "https://2130706433/",
            "https://10.0.0.1/",
            "https://192.168.1.1/",
            "https://[::1]/",
            "https://[0:0:0:0:0:0:0:1]/",
            "https://[::ffff:169.254.169.254]/",
            "https://[::ffff:a9fe:a9fe]/",
            "https://[fe80::1]/",
            "https://[fc00::1]/",
            "https://user:pass@example.com/",
        ] {
            assert!(compile_open_url_args(&json!({"url": bad})).is_err(), "must reject {bad}");
        }

        assert_eq!(compile_read_table_args(&json!({})).unwrap(), 50);
        assert_eq!(compile_read_table_args(&json!({"max_rows": 500})).unwrap(), 100);
        assert!(compile_read_table_args(&json!({"max_rows": 0})).is_err());
    }

    #[test]
    fn batch_v2_and_focused_input_enforce_16_cap_block_recursion_and_preserve_single_tool() {
        let tools = answer(&json!({"id": 20, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        for name in ["batch", "focused_input"] {
            assert!(actions.iter().any(|v| v == name), "missing action {name}");
        }

        let macro_steps = compile_batch_steps(&json!({
            "steps": [
                {"op": "tap", "target": "Long Note"},
                {"op": "press_keys", "keys": ["select_all", "backspace"]},
                {"op": "type", "text": "BatchOK"},
                {"op": "read_value", "target": "Long Note"},
                {"op": "wait_for", "mode": "appear", "text": "BatchOK", "timeout_ms": 1000},
                {"op": "assert_screen", "must_contain": ["BatchOK"], "expected_app": "test.pilot.ClockTest"},
                {"op": "screen_delta", "since_frame": "6708e328"},
                {"op": "swipe", "direction": "up", "duration": 0.25},
                {"op": "edge_back"},
                {"op": "home"}
            ]
        })).unwrap();
        assert_eq!(macro_steps.len(), 10);
        assert_eq!(macro_steps[1]["keys"], json!(["select_all", "backspace"]));
        assert_eq!(macro_steps[5]["must_contain"], json!(["BatchOK"]));

        // Strictly reject recursive batch and > 16 steps
        assert!(compile_batch_steps(&json!({"steps": [{"op": "batch", "steps": []}]})).is_err());
        let seventeen: Vec<Value> = (0..17).map(|_| json!({"op": "wait", "seconds": 0.1})).collect();
        assert!(compile_batch_steps(&json!({"steps": seventeen})).is_err());
    }

    #[test]
    fn find_element_and_gesture_validate_bounds_and_preserve_single_tool() {
        let tools = answer(&json!({"id": 21, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        for name in ["find_element", "gesture"] {
            assert!(actions.iter().any(|v| v == name), "missing action {name}");
        }

        let fe = compile_find_element_payload(&json!({
            "query": "Row 25",
            "role": "cell",
            "auto_scroll": 5,
            "direction": "down",
            "max_matches": 30
        })).unwrap();
        assert_eq!(fe["query"], "Row 25");
        assert_eq!(fe["role"], "cell");
        assert_eq!(fe["auto_scroll"], 5);
        assert_eq!(fe["max_matches"], 20);
        assert!(compile_find_element_payload(&json!({})).is_err());
        assert!(compile_find_element_payload(&json!({"query": "x", "auto_scroll": 6})).is_err());
        assert!(compile_find_element_payload(&json!({"query": "x", "direction": "left"})).is_err());

        let g_dt = compile_gesture_payload(&json!({"gesture": "double_tap", "element_id": 7})).unwrap();
        assert_eq!(g_dt["gesture"], "double_tap");
        assert_eq!(g_dt["element_id"], 7);
        let g_lp = compile_gesture_payload(&json!({"gesture": "long_press", "x": 120, "y": 300, "duration_ms": 600})).unwrap();
        assert_eq!(g_lp["duration_ms"], 600);
        let g_pinch = compile_gesture_payload(&json!({"gesture": "pinch", "scale": 1.75})).unwrap();
        assert_eq!(g_pinch["scale"], 1.75);

        assert!(compile_gesture_payload(&json!({"gesture": "spin", "x": 10, "y": 10})).is_err());
        assert!(compile_gesture_payload(&json!({"gesture": "double_tap"})).is_err());
        assert!(compile_gesture_payload(&json!({"gesture": "long_press", "x": 10, "y": 10, "duration_ms": 100})).is_err());
        assert!(compile_gesture_payload(&json!({"gesture": "long_press", "x": 10, "y": 10, "duration_ms": 4000})).is_err());
        assert!(compile_gesture_payload(&json!({"gesture": "pinch", "scale": 0.1})).is_err());
        assert!(compile_gesture_payload(&json!({"gesture": "pinch", "scale": 4.5})).is_err());
    }

    #[test]
    fn app_state_and_safe_alert_inspector_enforce_bounds_and_preserve_single_tool() {
        let tools = answer(&json!({"id": 22, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        for name in ["app_state", "read_alerts", "dismiss_alert"] {
            assert!(actions.iter().any(|v| v == name), "missing action {name}");
        }

        assert_eq!(compile_app_state_args(&json!({"bundle_id": "com.apple.Preferences"})).unwrap(), "com.apple.Preferences");
        assert!(compile_app_state_args(&json!({"bundle_id": "bad bundle"})).is_err());
        assert!(compile_app_state_args(&json!({})).is_err());

        assert_eq!(compile_dismiss_alert_args(&json!({"button": "Keep Draft"})).unwrap(), "Keep Draft");
        assert_eq!(compile_dismiss_alert_args(&json!({"button": "Cancel"})).unwrap(), "Cancel");
        assert_eq!(compile_dismiss_alert_args(&json!({"button": "OK"})).unwrap(), "OK");
        assert!(compile_dismiss_alert_args(&json!({})).is_err());
        for destructive in [
            "Delete",
            "Delete Account",
            "Erase All Content",
            "Reset Settings",
            "Remove Card",
            "Sign Out",
            "Pay $19.99",
            "Buy Now",
            "Purchase",
            "Allow Always",
        ] {
            let err = compile_dismiss_alert_args(&json!({"button": destructive})).unwrap_err();
            assert!(err.contains("destructive_alert_blocked"), "must block {destructive}: {err}");
        }
    }

    #[test]
    fn read_controls_and_set_control_validate_bounds_and_preserve_single_tool() {
        let tools = answer(&json!({"id": 23, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        for name in ["read_controls", "set_control"] {
            assert!(actions.iter().any(|v| v == name), "missing action {name}");
        }

        let sw = compile_set_control_payload(&json!({"target": "Dark Mode", "value": "on"})).unwrap();
        assert_eq!(sw["target"], "Dark Mode");
        assert_eq!(sw["value"], "on");
        let sl = compile_set_control_payload(&json!({"element_id": 4, "value": 0.75})).unwrap();
        assert_eq!(sl["value"], 0.75);
        let st = compile_set_control_payload(&json!({"target": "Retry Limit", "control_action": "increment"})).unwrap();
        assert_eq!(st["control_action"], "increment");

        assert!(compile_set_control_payload(&json!({})).is_err());
        assert!(compile_set_control_payload(&json!({"target": "Volume", "value": 1.5})).is_err());
        assert!(compile_set_control_payload(&json!({"target": "Volume", "value": -0.1})).is_err());
        assert!(compile_set_control_payload(&json!({"target": "Retry Limit", "control_action": "jump"})).is_err());
        for sensitive in [
            "Face ID Lock",
            "Passcode",
            "Password AutoFill",
            "Erase Data",
            "Reset Network",
            "Apple Pay Wallet",
            "Payment Method",
            "Two-Factor Auth",
            "Privacy Mode",
            "Location Services",
            "Biometric Unlock",
        ] {
            let err = compile_set_control_payload(&json!({"target": sensitive, "value": "off"})).unwrap_err();
            assert!(err.contains("sensitive_control_blocked"), "must block {sensitive}: {err}");
        }
    }

    #[test]
    fn device_metrics_and_press_hardware_enforce_allowlist_and_preserve_single_tool() {
        let tools = answer(&json!({"id": 24, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        for name in ["device_metrics", "press_hardware"] {
            assert!(actions.iter().any(|v| v == name), "missing action {name}");
        }

        for ok_btn in ["volume_up", "VOLUME_DOWN", " home ", "app_switcher"] {
            let parsed = compile_press_hardware_args(&json!({"button": ok_btn})).unwrap();
            assert!(["volume_up", "volume_down", "home", "app_switcher"].contains(&parsed.as_str()));
        }
        assert!(compile_press_hardware_args(&json!({})).unwrap_err().contains("unsafe_hardware_blocked"));
        for blocked in [
            "power",
            "lock",
            "sos",
            "siri",
            "reboot",
            "side",
            "sleep",
            "action",
            "camera",
            "mute",
            "unknown_btn",
        ] {
            let err = compile_press_hardware_args(&json!({"button": blocked})).unwrap_err();
            assert!(err.contains("unsafe_hardware_blocked"), "must block {blocked}: {err}");
        }
    }

    #[test]
    fn set_picker_and_list_links_validate_bounds_and_preserve_single_tool() {
        let tools = answer(&json!({"id": 25, "method": "tools/list"}), &mut Handed::default()).unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let actions = list[0]["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap();
        for name in ["set_picker", "list_links"] {
            assert!(actions.iter().any(|v| v == name), "missing action {name}");
        }

        let pk = compile_set_picker_payload(&json!({"value": "  Crisp ", "wheel_index": 1, "target": "Quality"})).unwrap();
        assert_eq!(pk["value"], "Crisp");
        assert_eq!(pk["wheel_index"], 1);
        assert_eq!(pk["target"], "Quality");

        assert!(compile_set_picker_payload(&json!({})).is_err());
        assert!(compile_set_picker_payload(&json!({"value": "   "})).is_err());
        assert!(compile_set_picker_payload(&json!({"value": "Fast", "wheel_index": 9})).is_err());
        for sens in ["PIN Code", "Passcode Wheel", "CVV Code", "Security Key", "Face ID Lock", "OTP Picker"] {
            let err = compile_set_picker_payload(&json!({"value": "1234", "target": sens})).unwrap_err();
            assert!(err.contains("sensitive_control_blocked"), "must block {sens}: {err}");
        }

        assert_eq!(compile_list_links_args(&json!({})).unwrap(), 50);
        assert_eq!(compile_list_links_args(&json!({"max_items": 250})).unwrap(), 100);
        assert_eq!(compile_list_links_args(&json!({"max_items": 12})).unwrap(), 12);
        assert!(compile_list_links_args(&json!({"max_items": 0})).is_err());
    }
}
