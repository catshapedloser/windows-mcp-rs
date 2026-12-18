//! A job that only walks to a screen, done once, is walked there again without a model. It lives
//! here, in the phone's own tool, so what was learned on the iPhone can only replay on the iPhone.
//! Each job is a new process, so it is kept in a file: a fingerprint of the words and of the page
//! reached (never either one), and the taps to get there.

use serde_json::{json, Map, Value};

use crate::session::{home, Session};

const KEPT: usize = 100;
/// A job starts with one of these or is thought about every time: walking to a screen is safe to
/// do again, while "turn on" or "add" would undo itself or make a second one.
const WALKS: &[&str] = &["open", "go", "show", "navigate", "take", "launch"];
/// The words alone are not the job: an answer is wanted, or they move with the screen or the clock.
const FRESH: &[&str] = &[
    "and", "tell", "what", "which", "read", "check", "count", "find", "list", "this", "that", "it", "them",
    "here", "there", "last", "next", "latest", "newest", "recent", "today", "tomorrow", "yesterday", "new",
];
/// Never tapped from memory, in the words or on the screen.
const GRAVE: &[&str] = &[
    "send", "delete", "remove", "erase", "reset", "buy", "pay", "order", "call", "dial", "confirm", "book",
    "post", "share", "sign", "install", "allow", "trust", "off", "on", "add", "save", "submit", "accept",
    "join", "subscribe", "purchase", "transfer", "clear", "start", "stop", "turn", "enable", "disable",
    "follow", "unfollow", "block", "report", "leave",
];

/// Stable across builds, so a job learned before an update is still known after it.
fn mark(text: &str) -> String {
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    format!("{hash:016x}")
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

fn key(task: &str) -> Option<String> {
    let mut said = words(task);
    // "then" and "the" change nothing about where a walk goes.
    said.retain(|w| !["then", "the", "please", "to"].contains(&w.as_str()));
    let first = said.first()?.as_str();
    // "take me to" walks somewhere; "take a photo" does something.
    let walk = WALKS.contains(&first) && (first != "take" || said.get(1).is_some_and(|w| w == "me"));
    // "and" alone joins steps; a question after it is caught by its own word.
    let fresh = said.iter().any(|w| w != "and" && (FRESH.contains(&w.as_str()) || GRAVE.contains(&w.as_str())));
    (walk && !fresh).then(|| said.join(" "))
}

/// Lines that reach the same screen on another day. Numbers and points do not.
fn walkable(lines: &[String]) -> bool {
    lines.first().is_some_and(|l| l.starts_with("open ") || l == "home")
        && lines.iter().all(|line| {
            let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
            match verb {
                "home" | "back" | "scroll" | "expect" | "wait" | "open" => true,
                "tap" => {
                    !rest.starts_with(|c: char| c == '#' || c.is_ascii_digit())
                        && !words(rest).iter().any(|w| GRAVE.contains(&w.as_str()))
                }
                _ => false,
            }
        })
}

/// The app and page a reply says it is on.
pub fn window(said: &str) -> Option<&str> {
    let line = said.lines().find_map(|l| l.split_once("Window: ").map(|(_, rest)| rest))?;
    line.rsplit_once(" | screen").map(|(window, _)| window)
}

fn book() -> Option<(std::path::PathBuf, Map<String, Value>)> {
    let path = home().ok()?.join("repeats.json");
    let kept = std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    Some((path, kept))
}

fn write(path: &std::path::Path, kept: &Map<String, Value>) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(Value::Object(kept.clone()).to_string().as_bytes()));
}

/// Keeps a walk that just worked: every act went through, and it ended on a page with a name.
pub fn learn(task: &str, lines: &[String], end: &str) {
    let Some((path, mut kept)) = book() else { return };
    if keep(&mut kept, task, lines, end) {
        write(&path, &kept);
    }
}

fn keep(kept: &mut Map<String, Value>, task: &str, lines: &[String], end: &str) -> bool {
    let (Some(key), true) = (key(task), walkable(lines)) else { return false };
    let key = mark(&key);
    // A job already known was either just walked or started somewhere odd: the old way stays.
    if kept.contains_key(&key) {
        return false;
    }
    if kept.len() >= KEPT {
        kept.clear();
    }
    kept.insert(key, json!({"lines": lines, "end": mark(end)}));
    true
}

/// Walks a known job. None hands it to the model, which starts from whatever is on screen.
pub fn replay(task: &str) -> Option<String> {
    let key = mark(&key(task)?);
    let (path, mut kept) = book()?;
    let job = kept.get(&key)?;
    let lines: Vec<String> = serde_json::from_value(job["lines"].clone()).ok()?;
    let end = job["end"].as_str()?.to_string();
    // The file is only read as far as it would have been written.
    let mut session = Session::current().ok().filter(|_| walkable(&lines))?;
    // Where it ends is the proof. A line can fail only because the app was already part way there.
    let arrived = session.act(&lines).ok().and_then(|_| session.outline().ok());
    let arrived = arrived.and_then(|seen| window(&seen).filter(|w| mark(w) == end).map(str::to_string));
    let missed = if arrived.is_some() { 0 } else { job["missed"].as_u64().unwrap_or(0) + 1 };
    // Twice in a row and the way there has changed: it is learned again from scratch.
    if missed < 2 {
        kept[&key]["missed"] = json!(missed);
    } else {
        kept.remove(&key);
    }
    write(&path, &kept);
    arrived.map(|page| format!("Done: {} is open, the same way as last time.", page.rsplit(" - ").next().unwrap_or(&page)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(all: &[&str]) -> Vec<String> {
        all.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn only_a_walk_is_remembered() {
        assert_eq!(key("Open Settings, then General and About"), key("open settings general and about"));
        assert!(key("take me to Settings").is_some());
        for no in ["take a photo", "open Clock and add an alarm", "turn on dark mode", "open Messages and send it", "open Settings and tell me the version", "go back to that"] {
            assert_eq!(key(no), None, "{no}");
        }
        assert!(walkable(&lines(&["open Settings", "tap General", "scroll down 1", "tap About"])));
        for no in [&["tap General"][..], &["open Settings", "tap #19"], &["open Mail", "tap Send"], &["open Notes", "type hi"]] {
            assert!(!walkable(&lines(no)), "{no:?}");
        }
    }

    #[test]
    fn neither_the_words_nor_the_page_is_written_down() {
        let mut kept = Map::new();
        let walk = lines(&["open Settings", "tap General"]);
        assert!(keep(&mut kept, "open Settings and General then About", &walk, "com.apple.Preferences | About"));
        let file = Value::Object(kept).to_string();
        assert!(!file.contains("general about") && !file.contains("and general") && !file.contains("Preferences"), "{file}");
    }

    #[test]
    fn the_page_is_read_off_a_reply() {
        let said = "done: tap About\nNow: settled. Window: com.apple.Preferences | Settings - About | screen 466x678 folded\nx";
        assert_eq!(window(said), Some("com.apple.Preferences | Settings - About"));
        assert_eq!(window("Now: no change seen"), None);
    }
}
