//! Deliberately small local maintenance intents. Never interpret paths,
//! account names, arbitrary apps or text to execute from the instruction.
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Drive {
    None,
    Inspect,
    Ensure,
}

fn drop_lead<'a>(s: &'a str, prefixes: &[&str]) -> &'a str {
    prefixes.iter().find_map(|p| s.strip_prefix(p)).unwrap_or(s)
}
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum Storage {
    Available,
    Estimate,
    Pilot,
    Reclaim,
}

fn trim_request(s: &str) -> &str {
    let mut t = s;
    loop {
        let v = drop_lead(
            t,
            &[
                "hey pilot ",
                "pilot ",
                "hey ",
                "can you ",
                "would you ",
                "could you ",
                "please ",
                "will you ",
                "go ahead and ",
                "i need you to ",
                "i want you to ",
            ],
        );
        if v == t {
            break;
        }
        t = v
    }
    t.strip_suffix(" please").unwrap_or(t)
}
// Correct a goal word only after an explicit cache request. The verb and
// target have to stand on their own. A typo never widens deletion scope.
fn space_word(word: &str) -> bool {
    if word == "space" {
        return true;
    }
    let a = word.as_bytes();
    let b = b"space";
    if !word.is_ascii() || a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let i = a.iter().zip(b).take_while(|(l, r)| l == r).count();
    match a.len().cmp(&b.len()) {
        std::cmp::Ordering::Less => a[i..] == b[i + 1..],
        std::cmp::Ordering::Greater => a[i + 1..] == b[i..],
        std::cmp::Ordering::Equal => {
            a[i + 1..] == b[i + 1..]
                || i + 1 < b.len()
                    && a[i] == b[i + 1]
                    && a[i + 1] == b[i]
                    && a[i + 2..] == b[i + 2..]
        }
    }
}
fn storage_goal(body: &str) -> Option<&str> {
    for sep in [
        " to free up ",
        " to get back ",
        " to free ",
        " to gain ",
        " to save ",
        " to make ",
        " to get ",
        " to reclaim ",
        " so i have ",
        " for ",
    ] {
        if let Some((target, reason)) = body.split_once(sep) {
            let mut words = reason.split_whitespace().rev();
            let noun = words.next()?;
            if (space_word(noun) || matches!(noun, "storage" | "room"))
                && words.all(|w| {
                    matches!(
                        w,
                        "some"
                            | "more"
                            | "a"
                            | "bit"
                            | "of"
                            | "little"
                            | "extra"
                            | "disk"
                            | "free"
                            | "storage"
                            | "much"
                            | "needed"
                    )
                })
            {
                return Some(target);
            }
        }
    }
    None
}
fn storage(s: &str) -> Option<Storage> {
    let s = trim_request(s);
    if s.is_empty() || s.len() > 225 {
        return None;
    }
    let tokens = s.split_whitespace().collect::<Vec<_>>();
    let any = |list: &[&str]| tokens.iter().any(|v| list.contains(v));
    let temp = any(&[
        "temp",
        "temporary",
        "cache",
        "caches",
        "cached",
        "junk",
        "rebuildable",
        "previews",
    ]);
    let disk = any(&["space", "storage", "disk", "capacity"]);
    if !temp && !disk {
        return None;
    }
    if any(&[
        "not",
        "don't",
        "dont",
        "never",
        "cancel",
        "without",
        "unless",
        "except",
        "skip",
        "instead",
        "pretend",
        "explain",
        "instructions",
        "write",
        "draft",
        "if",
        "what's",
        "why",
        "should",
        "stop",
        "quote",
        "example",
    ]) {
        return None;
    }
    if [
        "what ",
        "how much ",
        "show ",
        "check ",
        "estimate ",
        "preview ",
        "scan ",
        "find ",
    ]
    .iter()
    .any(|p| s.starts_with(p))
    {
        if disk
            && !any(&[
                "app", "drive", "file", "files", "folder", "folders", "windows", "linux", "pc",
                "server", "iphone", "external", "usb", "network", "macbook", "mini", "other",
            ])
        {
            return Some(
                if temp
                    || any(&[
                        "could",
                        "reclaim",
                        "save",
                        "clean",
                        "clear",
                        "recover",
                        "freed",
                        "reclaimable",
                    ])
                {
                    Storage::Estimate
                } else {
                    Storage::Available
                },
            );
        }
        if temp
            && (s.contains("how much") || s.starts_with("estimate ") || s.starts_with("preview "))
        {
            return Some(Storage::Estimate);
        }
        return None;
    }
    let body = drop_lead(
        s,
        &[
            "clear up ",
            "clear out ",
            "clean out ",
            "clean up ",
            "free up ",
            "get rid of ",
            "make room by removing ",
            "reclaim ",
            "recover ",
            "clean ",
            "clear ",
            "purge ",
            "empty ",
            "free ",
            "do a quick cleanup of ",
            "tidy up ",
            "delete ",
            "remove ",
        ],
    );
    if body == s || body.is_empty() {
        return None;
    }
    let body = if temp {
        storage_goal(body).unwrap_or(body)
    } else {
        body
    };
    let mut subject = false;
    for word in body.split_whitespace() {
        match word {
            "temp" | "temporary" | "cache" | "caches" | "cached" | "junk" | "rebuildable"
            | "space" | "storage" | "disk" | "previews" => subject = true,
            "some" | "any" | "more" | "a" | "an" | "bit" | "little" | "few" | "of" | "old"
            | "leftover" | "unused" | "unneeded" | "unnecessary" | "stale" | "extra" | "safe"
            | "disposable" | "eligible" | "available" | "my" | "the" | "this" | "your" | "me"
            | "on" | "in" | "from" | "for" | "off" | "back" | "up" | "here" | "quickly"
            | "safely" | "local" | "mac" | "mac's" | "machine" | "device" | "computer"
            | "laptop" | "desktop" | "pilot" | "pilot's" | "circuitpaw" | "startup" | "drive" => {}
            "files" | "file" | "data" | "stuff" if temp => {}
            "and" if temp && (body.contains("and cache") || body.contains("and temp")) => {}
            _ => return None,
        }
    }
    if !subject
        || (s.starts_with("free ") && !disk)
        || (!temp && !any(&["space", "storage"]))
        || (any(&["remove", "delete", "empty", "purge"]) && !temp)
    {
        return None;
    }
    if s.contains("pilot") || body.contains("previews") {
        Some(Storage::Pilot)
    } else {
        Some(Storage::Reclaim)
    }
}
/// The provider can request only the same bounded local operation authorized
/// by the owner's words. Never pass paths, globs or a model-proposed target.
pub(super) fn tool_scope(raw: &str, action: &str) -> Option<Storage> {
    let (_, selected) = request(raw)?;
    match action {
        "storage" if selected.is_some() => Some(if selected == Some(Storage::Available) {
            Storage::Available
        } else {
            Storage::Estimate
        }),
        "clear_cache"
            if matches!(selected, Some(Storage::Reclaim | Storage::Pilot))
                && !raw.contains(" before ")
                && !raw.contains(" first ")
                && !raw.split_whitespace().any(|t| {
                    matches!(
                        t,
                        "not"
                            | "never"
                            | "don't"
                            | "dont"
                            | "without"
                            | "instead"
                            | "stop"
                            | "cancel"
                            | "ask"
                            | "confirm"
                    )
                }) =>
        {
            selected
        }
        _ => None,
    }
}
fn drive(s: &str) -> Option<Drive> {
    let rest = drop_lead(
        s,
        &[
            "make sure that ",
            "make sure ",
            "start ",
            "open ",
            "check if ",
            "check that ",
            "check on ",
            "check ",
            "verify that ",
            "verify ",
            "is ",
            "how is ",
            "what is the status of ",
        ],
    );
    let action = if s.starts_with("make sure ") || s.starts_with("start ") || s.starts_with("open ")
    {
        Drive::Ensure
    } else {
        Drive::Inspect
    };
    let rest = drop_lead(rest, &["my ", "the "]);
    let suffix = rest.strip_prefix("google drive")?;
    let suffix = drop_lead(suffix, &[" for desktop"]);
    let status = drop_lead(suffix, &[" is ", " "]);
    matches!(
        status,
        "" | "status"
            | "sync status"
            | "working"
            | "running"
            | "syncing"
            | "running and syncing"
            | "running and in sync"
            | "running and synchronizing"
            | "up to date"
            | "in sync"
            | "still syncing"
            | "synced"
            | "syncing properly"
            | "working and syncing"
            | "backed up"
    )
    .then_some(action)
}
pub(super) fn request(normalized: &str) -> Option<(Value, Option<Storage>)> {
    if ![
        "drive", "cache", "temp", "space", "storage", "disk", "previews",
    ]
    .iter()
    .any(|k| normalized.contains(k))
    {
        return None;
    }
    let s = trim_request(normalized);
    let (mode, action) = if let Some(mode) = storage(s) {
        (Some(mode), Drive::None)
    } else if let Some(d) = drive(s) {
        (None, d)
    } else {
        let (a, b) = s.split_once(" and ")?;
        let b = drop_lead(b, &["then ", "also "]);
        if let Some(mode) = storage(a) {
            (Some(mode), drive(b)?)
        } else {
            (Some(storage(b)?), drive(a)?)
        }
    };
    Some((
        json!({"phase":"mac_maintenance","clear_cache":matches!(mode,Some(Storage::Pilot|Storage::Reclaim)),"inspect_drive":action!=Drive::None,"start_drive":action==Drive::Ensure}),
        mode,
    ))
}

/// A follow-up may inspect state again. It never repeats an action. Keep
/// only a short-lived subject, with a separate source for phone directions.
#[derive(Default)]
pub(super) enum Conversation {
    #[default]
    New,
    Last {
        at: std::time::Instant,
        phone: bool,
        disk: bool,
        drive: bool,
    },
}
impl Conversation {
    pub(super) fn accept(&mut self, s: &str, phone: bool) -> Option<(Value, Option<Storage>)> {
        use std::time::{Duration, Instant};
        let previous = std::mem::take(self);
        let task = if let Some(task) = request(s) {
            task
        } else if let Self::Last {
            at,
            phone: origin,
            disk,
            drive,
        } = previous
        {
            if origin != phone || at.elapsed() > Duration::from_secs(300) {
                return None;
            }
            let short = trim_request(s);
            if !matches!(
                short,
                "how about now"
                    | "what about now"
                    | "and now"
                    | "check again"
                    | "check it again"
                    | "how about now though"
                    | "check now"
                    | "what about it now"
                    | "any change"
                    | "is that better"
                    | "did it work"
                    | "try again"
                    | "try it again"
                    | "how much now"
                    | "how much space now"
                    | "how much space is left"
                    | "what's left"
                    | "whats left"
            ) {
                return None;
            }
            let mode = disk.then_some(Storage::Available);
            (
                json!({"phase":"mac_maintenance","clear_cache":false,"inspect_drive":drive,"start_drive":false,"recheck":true}),
                mode,
            )
        } else {
            return None;
        };
        *self = Self::Last {
            at: Instant::now(),
            phone,
            disk: task.1.is_some(),
            drive: task.0["inspect_drive"] == true,
        };
        Some(task)
    }
}
pub(super) fn dispatch(
    mut packet: Value,
    mode: Option<Storage>,
    dir: &std::path::Path,
    out: tokio::sync::mpsc::Sender<(u64, Value)>,
) {
    let root = dir.to_owned();
    let generation = crate::interrupt::global().generation();
    tokio::spawn(async move {
        if let Some(mode) = mode {
            let Some(body) = super::storage::perform(root, mode, generation).await else {
                return;
            };
            packet["storage"] = json!(body);
        }
        if crate::interrupt::global().generation() == generation {
            let _ = out.send((u64::MAX, packet)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    fn run(text: &str) -> Option<Value> {
        request(&super::super::normalized(text)).map(|m| m.0)
    }
    #[test]
    fn varied_storage_instructions() {
        for s in [
            "Clear some temp space on the Mac",
            "Clear my temp data for some soace",
            "Clear my temp data for some space",
            "Please clear my temporary files to make some room",
            "Free up my temp cache for a little disk spcae",
            "Clean out my cached data to free up space",
            "Clear some temp stuff for more storage",
            "Please free up space on this Mac",
            "can you clear out some of my temporary files",
            "clear temp files and caches",
            "clear my mac's cache",
            "reclaim disk space",
            "clear up some space on this computer",
        ] {
            let t = super::super::normalized(s);
            assert_eq!(request(&t).unwrap().1, Some(Storage::Reclaim), "{s}");
            assert_eq!(tool_scope(&t, "clear_cache"), Some(Storage::Reclaim));
        }
        for s in [
            "how much space can you clear",
            "how much space do I have",
            "what cache files could you clear",
            "don't clear any files",
            "delete all my downloads",
            "clear space on the other computer",
            "remove my google drive cache",
            "how to clear my cache",
            "clear the folder called temp",
            "clear my photos",
            "clear my files",
            "clear cache but ask first",
            "clear space on my iphone",
            "write me a script to clear temp files",
        ] {
            let t = super::super::normalized(s);
            assert!(tool_scope(&t, "clear_cache").is_none(), "{s}");
            assert!(
                !matches!(
                    request(&t),
                    Some((_, Some(Storage::Reclaim | Storage::Pilot)))
                ),
                "{s}"
            );
        }
    }
    #[test]
    fn rechecks_are_read_only_and_scoped() {
        let mut thread = Conversation::default();
        assert!(thread.accept("how about now", true).is_none());
        let original = "clear my temp data for some soace";
        assert_eq!(
            thread.accept(original, true).unwrap().1,
            Some(Storage::Reclaim)
        );
        let (msg, mode) = thread.accept("how about now", true).unwrap();
        assert_eq!(mode, Some(Storage::Available));
        assert_eq!(msg["clear_cache"], false);
        assert_eq!(msg["start_drive"], false);
        assert!(thread.accept("how about now", false).is_none());
        thread.accept(original, true);
        thread.accept("read my draft", true);
        assert!(thread.accept("how about now", true).is_none());
        for s in [
            "clear my temp data for some other application",
            "clear that folder for some soace",
            "clear my temp data for some soace but wait",
            "use the app and clear temp data",
            "clear my temp files and delete a report",
        ] {
            assert!(request(s).is_none(), "{s}");
            assert!(tool_scope(s, "clear_cache").is_none(), "{s}");
        }
        for spelling in ["space", "spaec", "spce", "soace", "sapce", "spacce"] {
            assert!(space_word(spelling), "{spelling}")
        }
        for spelling in ["other", "drive", "spacebar", "share", "sync", "iCloud", ""] {
            assert!(!space_word(spelling), "{spelling}")
        }
    }
    #[test]
    fn phone_regression() {
        let task =
            run("Clear some of my temp cache and make sure my Google Drive is running and syncing")
                .unwrap();
        assert_eq!(
            task,
            json!({"phase":"mac_maintenance","clear_cache":true,"inspect_drive":true,"start_drive":true})
        );
        assert_eq!(run("hey Pilot, can you please clean up my temporary files and then make sure that Google Drive is running?"),Some(task));
        for input in [
            "Is my Google Drive syncing?",
            "Check Google Drive sync status",
            "How is Google Drive for desktop?",
        ] {
            let item = run(input).unwrap();
            assert_eq!(item["start_drive"], false);
            assert_eq!(item["clear_cache"], false);
        }
    }
    #[test]
    fn reject_other_meanings_and_extra_steps() {
        for input in [
            "don't clear my temp files",
            "what happens if I clear my temp files",
            "clear my browser cache",
            "empty my cache and my files",
            "clear my Google Drive cache",
            "clear my temp cache and send an email",
            "clear my temp files and make sure Google Drive is not running",
            "open Google Drive and delete the report",
            "check Google Drive folder",
            "find the report in my Google Drive",
            "write a note clear the temp cache",
            "do not start Google Drive",
            "clear my temp files in /tmp",
            "Check Google Drives",
            "open Google Drive backup settings",
        ] {
            assert!(run(input).is_none(), "{input}");
        }
    }
}
