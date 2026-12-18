//! The iPhone as a computer: `computer: "iphone"` on Pilot's own tools.
//!
//! Pilot's words are turned into act lines for Pilot Hands, which is kept
//! running as one child so it remembers what it last showed.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub fn is_phone(computer: &str) -> bool {
    ["iphone", "phone"].iter().any(|name| computer.eq_ignore_ascii_case(name))
}

/// `stopped` is asked while the phone works: a list already sent is ended on the phone.
pub async fn call(name: &str, args: Value, stopped: impl Fn() -> bool) -> Value {
    let asked = match translate(name, &args) {
        Ok(asked) => asked,
        Err(why) => return refusal(&why),
    };
    let said = run(asked, &stopped).await;
    if name != "App" || !unchanged(&said) || stopped() {
        return said;
    }
    // The app was already in front. Its screen comes along, or the next turn
    // is spent asking for it.
    with_screen(said, run(json!({"action": "look"}), &stopped).await)
}

fn unchanged(said: &Value) -> bool {
    said["isError"] != true && said["content"][0]["text"].as_str().is_some_and(|t| t.contains("Now: no change seen"))
}

fn with_screen(mut said: Value, seen: Value) -> Value {
    if let (false, Some(had), Some(now)) = (seen["isError"] == true, said["content"][0]["text"].as_str(), seen["content"][0]["text"].as_str()) {
        said["content"][0]["text"] = json!(format!("{had}\n{now}"));
    }
    said
}

async fn run(asked: Value, stopped: &impl Fn() -> bool) -> Value {
    // Only an act can start a countdown.
    let watch = (asked["action"] == "act").then(Watch::start).flatten();
    let mut working = tokio::task::spawn_blocking(move || ask(asked));
    let done = loop {
        match tokio::time::timeout(Duration::from_millis(150), &mut working).await {
            Ok(done) => break done,
            // Said again each round, in case the first one got there before the list did.
            Err(_) if stopped() || watch.as_ref().is_some_and(Watch::held) => {
                tokio::task::spawn_blocking(cut);
            }
            Err(_) => {}
        }
    };
    match done {
        Ok(Ok(result)) => without_film(result),
        Ok(Err(why)) => refusal(&why),
        Err(e) => refusal(&e.to_string()),
    }
}

/// A `hands` that reports the phone's countdowns, so they show on this Mac too.
struct Watch {
    child: Child,
    held: Arc<AtomicBool>,
}

impl Watch {
    fn start() -> Option<Watch> {
        let mut child = Command::new(program()).arg("holds").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        let lines = BufReader::new(child.stdout.take()?).lines();
        let held = Arc::new(AtomicBool::new(false));
        let wants = held.clone();
        std::thread::spawn(move || {
            let mut mirror = crate::pilot::hold::Mirror::default();
            let (to, from) = std::sync::mpsc::channel();
            std::thread::spawn(move || lines.map_while(Result::ok).for_each(|line| drop(to.send(line))));
            loop {
                let hold = match from.recv_timeout(Duration::from_millis(50)) {
                    Ok(line) => serde_json::from_str::<Value>(&line).is_ok_and(|step| mirror.step(&step)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => mirror.held(),
                    Err(_) => break,
                };
                if hold {
                    wants.store(true, Ordering::SeqCst);
                }
            }
        });
        Some(Watch { child, held })
    }

    fn held(&self) -> bool {
        self.held.load(Ordering::SeqCst)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A second `hands`, because the kept one is busy with the list being ended.
fn cut() {
    let _ = Command::new(program()).arg("cut").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// Pilot sends no film strip from the phone, so the line pointing at one is
/// dropped before a model pays for it.
fn without_film(mut result: Value) -> Value {
    for part in result["content"].as_array_mut().into_iter().flatten() {
        if let Some(text) = part["text"].as_str().filter(|t| t.contains("\nMotion: ")) {
            part["text"] = json!(text.lines().filter(|l| !l.starts_with("Motion: ")).collect::<Vec<_>>().join("\n"));
        }
    }
    result
}

fn refusal(why: &str) -> Value {
    json!({"content": [{"type": "text", "text": why}], "isError": true})
}

/// A Pilot tool call as the arguments of the `phone` tool. Anything a phone
/// cannot do is said, never guessed at.
fn translate(name: &str, args: &Value) -> Result<Value, String> {
    let said = |key: &str| args[key].as_str().map(str::trim).filter(|s| !s.is_empty());
    // Some models send numbers as text.
    let number = |key: &str| args[key].as_u64().or_else(|| args[key].as_str()?.trim().parse::<u64>().ok());
    let target = || -> Option<String> {
        if let Some(id) = number("label") {
            return Some(format!("#{id}"));
        }
        // A name instead of an id: it stays true after the screen changes, so a Batch of named steps works in one turn.
        // (loc as text, or label as text that is not a number.) One line only: a break would start another act line.
        if let Some(name) = ["loc", "label"].iter().find_map(|k| said(k)).filter(|n| !n.contains(['\n', '\r'])) {
            return Some(name.to_string());
        }
        match args["loc"].as_array()?.as_slice() {
            [x, y] => Some(format!("{} {}", x.as_i64()?, y.as_i64()?)),
            _ => None,
        }
    };
    let mut lines = match name {
        "Snapshot" => return Ok(json!({"action": "look", "find": args["find"]})),
        // Look's region is the closer view: that part of the phone, filled out, in the points a tap uses.
        "Look" | "Screenshot" => return Ok(json!({"action": "screenshot", "region": args["region"]})),        "Click" => {
            let target = target().ok_or("Click needs label or loc")?;
            let verb = match (said("button").unwrap_or("left"), number("clicks").unwrap_or(1)) {
                ("left", 1) => "tap",
                ("left", 2) => "dclick",
                ("right", 1) => "press",
                _ => return Err("A phone can tap, double tap, or press and hold (button right).".into()),
            };
            vec![format!("{verb} {target}")]
        }
        "Type" => {
            let text = args["text"].as_str().ok_or("Type needs text")?;
            let mut lines: Vec<String> = target().map(|t| format!("tap {t}")).into_iter().collect();
            // What is typed next, or delete, replaces the selection.
            if args["clear"] == true {
                lines.push("key cmd+a".into());
                if text.is_empty() {
                    lines.push("key delete".into());
                }
            }
            // One line on the wire: the runner turns these two back into what was meant.
            if !text.is_empty() {
                lines.push(format!("type {}", text.replace('\\', "\\\\").replace('\n', "\\n")));
            }
            if args["press_enter"] == true {
                lines.push("key return".into());
            }
            lines
        }
        "Scroll" => {
            let way = match said("direction").unwrap_or("down") {
                way @ ("up" | "down" | "left" | "right") => way,
                other => return Err(format!("Cannot scroll {other}")),
            };
            vec![format!("scroll {way} {}", number("wheel_times").unwrap_or(1).clamp(1, 20))]
        }
        "App" => match (said("mode").unwrap_or("launch"), said("name")) {
            // The Mac's name for the same app: said first by habit, and a whole turn lost to the miss.
            ("launch" | "switch", Some(app)) if ["system settings", "system preferences"].contains(&app.to_lowercase().as_str()) => vec!["open Settings".to_string()],
            ("launch" | "switch", Some(app)) => vec![format!("open {app}")],
            _ => return Err("On the phone, App can only open an app by name.".into()),
        },
        // The desktop's marks, drawn on the phone: same shapes, same clear, so an agent
        // that knows annotate needs nothing new.
        // A mark aimed at something by its words (target_ref) is found by the phone where it is
        // now, so it needs no coordinates: circle NAME, box NAME.
        "Batch" if args["action"] == "annotate" && named_marks(&args["shapes"]).is_some() => {
            return Ok(json!({"action": "act", "lines": named_marks(&args["shapes"]), "see": args["see"]}));
        }
        "Batch" if args["action"] == "annotate" => {
            return Ok(json!({"action": "annotate", "shapes": args["shapes"], "ttl_ms": args["ttl_ms"], "see": args["see"]}));
        }
        "Batch" if args["action"] == "annotate_clear" => return Ok(json!({"action": "annotate_clear", "tag": args["tag"]})),
        "Batch" => return chain(args),
        other => return Err(format!("{other} does not work on the iPhone. It has Snapshot, Screenshot, Click, Type, Scroll, App and Batch.")),
    };
    // An app's own name as proof adds nothing: `open` fails by itself, and on an
    // app already in front the words were there before, which reads as a miss.
    let own_name = |words: &str| name == "App" && said("name").is_some_and(|app| app.eq_ignore_ascii_case(words));
    if let Some(words) = said("expect").filter(|words| !own_name(words)) {
        lines.push(format!("expect {words}"));
    }
    if lines.iter().any(|line| line.contains(['\n', '\r'])) {
        return Err("An app name or expected words cannot run over two lines.".into());
    }
    Ok(json!({"action": "act", "lines": lines, "see": args["see"]}))
}

struct Hands {
    child: Child,
    to: ChildStdin,
    from: BufReader<ChildStdout>,
}

impl Drop for Hands {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

static HANDS: Mutex<Option<Hands>> = Mutex::new(None);

/// The tool the app carries, or `hands` from the path in a development build.
fn program() -> std::path::PathBuf {
    if let Some(named) = std::env::var_os("PILOT_HANDS") {
        return named.into();
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("PilotHandsCtl")))
        .filter(|bundled| bundled.is_file())
        .unwrap_or_else(|| "hands".into())
}

fn start() -> Result<Hands, String> {
    let mut child = Command::new(program())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Phone control is not available here: {e}"))?;
    let to = child.stdin.take().ok_or("no way to talk to Hands")?;
    let from = BufReader::new(child.stdout.take().ok_or("no way to hear Hands")?);
    Ok(Hands { child, to, from })
}

/// One call at a time: a phone has one screen. A failure is never sent again,
/// because the taps may already have happened.
fn ask(arguments: Value) -> Result<Value, String> {
    let mut held = HANDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let hands = match held.as_mut() {
        Some(hands) => hands,
        None => held.insert(start()?),
    };
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "phone", "arguments": arguments}});
    let mut line = String::new();
    let heard = writeln!(hands.to, "{request}")
        .and_then(|_| hands.to.flush())
        .and_then(|_| hands.from.read_line(&mut line));
    let reply = match heard {
        Ok(n) if n > 0 => serde_json::from_str::<Value>(&line).ok(),
        _ => None,
    };
    match reply.map(|mut r| r["result"].take()) {
        Some(mut result) if result.is_object() => {
            say_in_pilot_words(&mut result);
            Ok(result)
        }
        _ => {
            *held = None;
            Err("Lost touch with the iPhone. Look before doing that again.".into())
        }
    }
}

/// The phone's own words for how to tap, said as this tool's arguments: a name works from
/// `loc`, so a model can Batch named steps instead of looking after each one.
fn say_in_pilot_words(result: &mut Value) {
    for part in result["content"].as_array_mut().into_iter().flatten() {
        // A search that came back empty is an answer: said once here, so a model that was asked
        // for something that is not on the phone stops at it instead of trying other apps.
        if let Some(text) = part["text"].as_str().filter(|t| t.contains("also shown:") && t.contains("No Results")) {
            part["text"] = json!(format!("{text}\nThat search found nothing. If the job needs it, say it was not found and stop: do not search other apps."));
        }
        if let Some(text) = part["text"].as_str().filter(|t| t.contains("tap by name")) {
            part["text"] = json!(text.replace("(tap by name or #id)", "(Click loc \"name\", or label #id)").replace("(tap by name, or look)", "(Click loc \"name\", or look)"));
        }
    }
}

/// `circle NAME` or `box NAME` lines when every shape points at something by its words.
fn named_marks(shapes: &Value) -> Option<Vec<String>> {
    let shapes = shapes.as_array().filter(|all| !all.is_empty())?;
    shapes
        .iter()
        .map(|shape| {
            let words = shape["target_ref"].as_str().filter(|w| !w.is_empty() && !w.contains(['\n', '\r']) && !w.starts_with('#'))?;
            let verb = match shape["kind"].as_str()? {
                "circle" => "circle",
                "rect" => "box",
                _ => return None,
            };
            shape["x"].is_null().then(|| format!("{verb} {words}"))
        })
        .collect()
}

/// Batch steps as one list for the phone: one round trip, stopping at the
/// first miss. Every step must be for the phone, or nothing runs.
fn chain(args: &Value) -> Result<Value, String> {
    let steps = args["steps"].as_array().filter(|s| !s.is_empty()).ok_or("Batch needs steps")?;
    let outer = args["computer"].as_str();
    let mut lines = Vec::new();
    for (at, step) in steps.iter().enumerate() {
        let tool = step["tool"].as_str().unwrap_or("");
        if !step["args"]["computer"].as_str().or(outer).is_some_and(is_phone) || outer.is_some_and(|o| !is_phone(o)) {
            return Err("A Batch cannot mix the iPhone with a computer. Send them apart. Nothing ran.".into());
        }
        if !matches!(tool, "Click" | "Type" | "Scroll" | "App")
            || step.as_object().is_some_and(|o| o.keys().any(|k| !matches!(k.as_str(), "tool" | "args" | "verify_contains")))
        {
            return Err(format!("Step {}: on the iPhone a Batch step is Click, Type, Scroll or App, with args and at most verify_contains. Nothing ran.", at + 1));
        }
        let mut given = step["args"].clone();
        if let Some(words) = step["verify_contains"].as_str() {
            given["expect"] = json!(words);
        }
        let asked = translate(tool, &given).map_err(|why| format!("Step {}: {why}. Nothing ran.", at + 1))?;
        lines.extend(asked["lines"].as_array().into_iter().flatten().cloned());
    }
    Ok(json!({"action": "act", "lines": lines, "see": args["see"]}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(name: &str, args: Value) -> Value {
        translate(name, &args).unwrap()["lines"].clone()
    }

    #[test]
    fn a_mark_aimed_by_words_becomes_a_circle_line() {
        let said = translate("Batch", &json!({"computer": "iphone", "action": "annotate", "shapes": [{"kind": "circle", "target_ref": "Done"}, {"kind": "rect", "target_ref": "New Reminder"}]})).unwrap();
        assert_eq!(said["lines"], json!(["circle Done", "box New Reminder"]));
        let at_a_place = translate("Batch", &json!({"computer": "iphone", "action": "annotate", "shapes": [{"kind": "circle", "x": 1, "y": 2, "radius": 3}]})).unwrap();
        assert_eq!(at_a_place["action"], "annotate");
    }

    #[test]
    fn look_with_a_region_is_a_closer_picture_of_the_phone() {
        let said = translate("Look", &json!({"computer": "iphone", "region": [0, 0, 466, 120]})).unwrap();
        assert_eq!((said["action"].as_str(), said["region"].clone()), (Some("screenshot"), json!([0, 0, 466, 120])));
        assert!(translate("Screenshot", &json!({})).unwrap()["region"].is_null());
    }

    #[test]
    fn an_empty_search_is_said_once_as_an_answer() {
        let mut empty = json!({"content": [{"type": "text", "text": "buttons: Clear text #42\nalso shown: No Results #37; Check the spelling #38"}]});
        say_in_pilot_words(&mut empty);
        assert!(empty["content"][0]["text"].as_str().unwrap().ends_with("do not search other apps."));
        let mut fine = json!({"content": [{"type": "text", "text": "buttons: Open #1\nalso shown: Results #2"}]});
        say_in_pilot_words(&mut fine);
        assert!(!fine["content"][0]["text"].as_str().unwrap().contains("found nothing"));
    }

    #[test]
    fn annotate_goes_to_the_phone_as_the_desktop_writes_it() {
        let shapes = json!([{"kind": "circle", "x": 10, "y": 20, "radius": 5}]);
        let said = translate("Batch", &json!({"computer": "iphone", "action": "annotate", "shapes": shapes, "ttl_ms": 4000})).unwrap();
        assert_eq!(said["action"], "annotate");
        assert_eq!(said["shapes"], shapes);
        assert_eq!(said["ttl_ms"], 4000);
        let clear = translate("Batch", &json!({"computer": "iphone", "action": "annotate_clear", "tag": "cat"})).unwrap();
        assert_eq!((clear["action"].as_str(), clear["tag"].as_str()), (Some("annotate_clear"), Some("cat")));
    }

    #[test]
    fn a_phone_batch_is_one_list_and_never_spills_onto_the_mac() {
        let open = json!({"tool": "App", "args": {"computer": "iphone", "name": "Reminders"}, "verify_contains": "New Reminder"});
        let tap = json!({"tool": "Click", "args": {"computer": "iphone", "label": 7}});
        assert_eq!(lines("Batch", json!({"steps": [open, tap]})), json!(["open Reminders", "expect New Reminder", "tap #7"]));
        let bare = json!({"tool": "Click", "args": {"label": 7}});
        assert_eq!(lines("Batch", json!({"computer": "iphone", "steps": [bare]})), json!(["tap #7"]));
        for wrong in [
            json!({"steps": [open, bare]}),
            json!({"computer": "mini", "steps": [open]}),
            json!({"computer": "iphone", "steps": [{"tool": "PowerShell", "args": {"command": "ls"}}]}),
            json!({"computer": "iphone", "steps": [{"tool": "Click", "args": {"label": 1}, "on_error": "continue"}]}),
        ] {
            assert!(translate("Batch", &wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn an_apps_own_name_is_not_asked_for_again() {
        assert_eq!(lines("App", json!({"name": "Reminders", "expect": "reminders"})), json!(["open Reminders"]));
        assert_eq!(lines("App", json!({"name": "Reminders", "expect": "New Reminder"})), json!(["open Reminders", "expect New Reminder"]));
    }

    #[test]
    fn pilot_words_become_act_lines() {
        assert_eq!(lines("Click", json!({"label": 12})), json!(["tap #12"]));
        assert_eq!(lines("Click", json!({"label": "12", "clicks": "2"})), json!(["dclick #12"]));
        assert_eq!(lines("Click", json!({"loc": [40, 90], "button": "right"})), json!(["press 40 90"]));
        assert_eq!(
            lines("Type", json!({"label": 3, "text": "a\\n\nb", "press_enter": true, "expect": "Saved"})),
            json!(["tap #3", "type a\\\\n\\nb", "key return", "expect Saved"])
        );
        // A name taps by its words; a number sent as text is still an id.
        assert_eq!(lines("Click", json!({"loc": "New Reminder"})), json!(["tap New Reminder"]));
        assert_eq!(lines("Click", json!({"label": "Done"})), json!(["tap Done"]));
        assert_eq!(lines("Type", json!({"loc": "Title", "text": "x"})), json!(["tap Title", "type x"]));
        assert_eq!(
            lines("Batch", json!({"computer": "iphone", "steps": [{"tool": "Click", "args": {"loc": "New Reminder"}}, {"tool": "Type", "args": {"text": "Milk", "press_enter": true}}]})),
            json!(["tap New Reminder", "type Milk", "key return"])
        );
        assert_eq!(lines("Scroll", json!({"direction": "up", "wheel_times": 3})), json!(["scroll up 3"]));
        assert_eq!(lines("App", json!({"name": "System Settings"})), json!(["open Settings"]));
        assert_eq!(lines("App", json!({"name": "Maps"})), json!(["open Maps"]));
    }

    #[test]
    fn replies_name_the_way_to_tap_in_pilot_words() {
        let mut result = json!({"content": [{"type": "text", "text": "buttons (tap by name or #id): New #5; +3 more (tap by name, or look)"}]});
        say_in_pilot_words(&mut result);
        assert_eq!(result["content"][0]["text"], "buttons (Click loc \"name\", or label #id): New #5; +3 more (Click loc \"name\", or look)");
    }

    #[test]
    fn what_a_phone_cannot_do_is_refused() {
        assert!(translate("PowerShell", &json!({})).is_err());
        assert!(translate("Click", &json!({})).is_err());
        assert!(translate("Click", &json!({"loc": "New\nhome"})).is_err());
        let replaced = translate("Type", &json!({"label": 4, "text": "x", "clear": true})).unwrap();
        assert_eq!(replaced["lines"], json!(["tap #4", "key cmd+a", "type x"]));
        let emptied = translate("Type", &json!({"text": "", "clear": true})).unwrap();
        assert_eq!(emptied["lines"], json!(["key cmd+a", "key delete"]));
        assert!(translate("App", &json!({"name": "Maps\nhome"})).is_err());
        assert!(is_phone("iPhone") && !is_phone("mini"));
    }
}
