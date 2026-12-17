//! The iPhone as a computer: `computer: "iphone"` on Pilot's own tools.
//!
//! Pilot's words are turned into act lines for Pilot Hands, which is kept
//! running as one child so it remembers what it last showed.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;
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
    let mut working = tokio::task::spawn_blocking(move || ask(asked));
    let done = loop {
        match tokio::time::timeout(Duration::from_millis(150), &mut working).await {
            Ok(done) => break done,
            // Said again each round, in case the first one got there before the list did.
            Err(_) if stopped() => {
                tokio::task::spawn_blocking(cut);
            }
            Err(_) => {}
        }
    };
    match done {
        Ok(Ok(result)) => result,
        Ok(Err(why)) => refusal(&why),
        Err(e) => refusal(&e.to_string()),
    }
}

/// A second `hands`, because the kept one is busy with the list being ended.
fn cut() {
    let _ = Command::new(program()).arg("cut").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

fn refusal(why: &str) -> Value {
    json!({"content": [{"type": "text", "text": why}], "isError": true})
}

/// A Pilot tool call as the arguments of the `phone` tool. Anything a phone
/// cannot do is said, never guessed at.
fn translate(name: &str, args: &Value) -> Result<Value, String> {
    let said = |key: &str| args[key].as_str().map(str::trim).filter(|s| !s.is_empty());
    let target = || -> Option<String> {
        if let Some(id) = args["label"].as_u64() {
            return Some(format!("#{id}"));
        }
        match args["loc"].as_array()?.as_slice() {
            [x, y] => Some(format!("{} {}", x.as_i64()?, y.as_i64()?)),
            _ => None,
        }
    };
    let mut lines = match name {
        "Snapshot" => return Ok(json!({"action": "look", "find": args["find"]})),
        "Screenshot" => return Ok(json!({"action": "screenshot"})),
        "Click" => {
            let target = target().ok_or("Click needs label or loc")?;
            let verb = match (said("button").unwrap_or("left"), args["clicks"].as_u64().unwrap_or(1)) {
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
            vec![format!("scroll {way} {}", args["wheel_times"].as_u64().unwrap_or(1).clamp(1, 20))]
        }
        "App" => match (said("mode").unwrap_or("launch"), said("name")) {
            ("launch" | "switch", Some(app)) => vec![format!("open {app}")],
            _ => return Err("On the phone, App can only open an app by name.".into()),
        },
        other => return Err(format!("{other} does not work on the iPhone. It has Snapshot, Screenshot, Click, Type, Scroll and App.")),
    };
    if let Some(words) = said("expect") {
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
        Some(result) if result.is_object() => Ok(result),
        _ => {
            *held = None;
            Err("Lost touch with the iPhone. Look before doing that again.".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(name: &str, args: Value) -> Value {
        translate(name, &args).unwrap()["lines"].clone()
    }

    #[test]
    fn pilot_words_become_act_lines() {
        assert_eq!(lines("Click", json!({"label": 12})), json!(["tap #12"]));
        assert_eq!(lines("Click", json!({"loc": [40, 90], "button": "right"})), json!(["press 40 90"]));
        assert_eq!(
            lines("Type", json!({"label": 3, "text": "a\\n\nb", "press_enter": true, "expect": "Saved"})),
            json!(["tap #3", "type a\\\\n\\nb", "key return", "expect Saved"])
        );
        assert_eq!(lines("Scroll", json!({"direction": "up", "wheel_times": 3})), json!(["scroll up 3"]));
        assert_eq!(lines("App", json!({"name": "Maps"})), json!(["open Maps"]));
    }

    #[test]
    fn what_a_phone_cannot_do_is_refused() {
        assert!(translate("PowerShell", &json!({})).is_err());
        assert!(translate("Click", &json!({})).is_err());
        let replaced = translate("Type", &json!({"label": 4, "text": "x", "clear": true})).unwrap();
        assert_eq!(replaced["lines"], json!(["tap #4", "key cmd+a", "type x"]));
        let emptied = translate("Type", &json!({"text": "", "clear": true})).unwrap();
        assert_eq!(emptied["lines"], json!(["key cmd+a", "key delete"]));
        assert!(translate("App", &json!({"name": "Maps\nhome"})).is_err());
        assert!(is_phone("iPhone") && !is_phone("mini"));
    }
}
