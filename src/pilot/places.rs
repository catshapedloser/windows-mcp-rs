//! Pilot's own saved places, small notes and pending items. Only explicit
//! user instructions reach this store. Nothing is extracted from the screen,
//! provider history, address book or other agents' conversation databases.
use super::{context_access::private_text, normalized};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

#[path = "places_db.rs"]
mod db;
use db::exchange;
type Result<T> = std::result::Result<T, &'static str>;
const NO_LINK: &str = "Use a plain https link without a sign in, query or fragment.";
const NO_VALUE: &str =
    "Save a short label and value. Leave out passwords, payment details and private codes.";
const MISSING: &str =
    "I don’t have that saved. Say “Remember my ticket board is” followed by its address.";
const MAX_ITEMS: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Place,
    Note,
    Waiting,
    Resolved,
    Removed,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Entry {
    key: String,
    value: String,
    kind: Kind,
    shared: bool,
    revision: i64,
    origin: String,
}
#[derive(Debug, PartialEq)]
enum Command {
    Save {
        key: String,
        value: String,
        kind: Kind,
        shared: bool,
    },
    Recall(String),
    Open(String),
    List,
    Pending,
    Resolve(String),
    Forget(String),
    Undo(String),
    Capture(String, bool),
    Sync,
    Tip(&'static str),
}

fn clean(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 800
        && !text.chars().any(char::is_control)
        && !private_text(text)
        && text.chars().filter(|c| c.is_ascii_digit()).count() <= 15
        && ![
            "secret=",
            "oauth",
            "auth=",
            "eyjh",
            "bearer ",
            "code=",
            "token=",
            "mnemonic",
            "private_key",
            "passcode",
            "credential",
            "cookie=",
            "otp ",
            "social security",
        ]
        .iter()
        .any(|s| text.to_ascii_lowercase().contains(s))
}
fn label(s: &str) -> Option<String> {
    let key = normalized(s);
    let name = key
        .strip_prefix("my ")
        .or_else(|| key.strip_prefix("the "))
        .unwrap_or(&key);
    (clean(name)
        && name.len() <= 72
        && name.split_whitespace().count() <= 12
        && ![
            "stop",
            "resume",
            "pause",
            "cancel",
            "settings",
            "downloads",
            "documents",
            "desktop",
        ]
        .contains(&name))
    .then(|| name.to_owned())
}
fn approved_address(raw: &str) -> Result<String> {
    let v = raw.trim();
    if !v.starts_with("https://") || v.chars().any(|c| c.is_whitespace() || c == '\\') || !clean(v)
    {
        return Err(NO_LINK);
    }
    let parsed = url::Url::parse(v).map_err(|_| NO_LINK)?;
    if parsed.scheme() != "https"
        || parsed.domain().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed.port().is_some()
        || v.contains('@')
        || parsed.path().split('/').any(|s| {
            s.len() > 80
                || matches!(
                    s.to_ascii_lowercase().as_str(),
                    "signin" | "login" | "oauth" | "token" | "auth" | "reset" | "invite"
                )
        })
    {
        return Err(NO_LINK);
    }
    let decoded = url::form_urlencoded::parse(parsed.path().as_bytes())
        .next()
        .map(|x| x.0)
        .ok_or(NO_LINK)?;
    if !clean(&decoded) || !clean(parsed.as_str()) {
        return Err(NO_LINK);
    }
    Ok(parsed.to_string())
}
fn value(input: &str) -> Result<(Kind, String)> {
    if !clean(input) {
        return Err(NO_VALUE);
    }
    if input.starts_with("https://") {
        return Ok((Kind::Place, approved_address(input)?));
    }
    if input.contains("://")
        || input.contains('@')
        || input.starts_with("www.")
        || input.len() > 420
    {
        return Err(NO_LINK);
    }
    Ok((Kind::Note, input.to_owned()))
}
fn prefix<'a>(text: &'a str, forms: &[&str]) -> Option<&'a str> {
    forms.iter().find_map(|s| {
        text.get(..s.len())
            .filter(|prefix| prefix.eq_ignore_ascii_case(s))
            .map(|_| text[s.len()..].trim())
    })
}
fn named(s: &str) -> bool {
    s.split_whitespace().count() <= 9
        && [
            "board",
            "dashboard",
            "portal",
            "queue",
            "tracker",
            "wiki",
            "inbox page",
            "help desk",
            "ticket system",
            "service desk",
            "timesheet",
            "kanban",
            "runbook",
            "site",
            "calendar page",
            "project page",
        ]
        .iter()
        .any(|name| s.ends_with(name))
}
pub(super) fn speech(raw: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    let lower = raw.trim().to_ascii_lowercase();
    if lower.starts_with("undue changes to my ") {
        return Cow::Owned(format!("Undo {}", &raw.trim()[6..]));
    }
    if lower.starts_with("remember ") || lower.starts_with("remember, ") {
        let mut line = if lower.starts_with("remember, ") {
            raw.trim().replacen(", ", " ", 1)
        } else {
            raw.trim().to_string()
        };
        if !lower.contains(" is ") && !lower.contains("://") {
            for term in [
                " places the ",
                " places a ",
                " places an ",
                " places in ",
                " addresses the ",
            ] {
                if let Some(at) = line.to_ascii_lowercase().find(term) {
                    let word = if term.starts_with(" places") {
                        "place"
                    } else {
                        "address"
                    };
                    let end = at + term.trim_end().rfind(' ').unwrap_or(word.len() + 2);
                    if line.is_char_boundary(end) {
                        line.replace_range(at..end, &format!(" {word} is"))
                    }
                    break;
                }
            }
        }
        return Cow::Owned(line);
    }
    Cow::Borrowed(raw)
}
fn parse(raw: &str) -> Option<Command> {
    let raw = raw.trim().trim_end_matches(['.', '?', '!']).trim_end();
    let normalized_prefix;
    let raw = if let Some(rest) = prefix(raw, &["remember, ", "remember: "]) {
        normalized_prefix = format!("remember {rest}");
        &normalized_prefix
    } else {
        raw
    };
    let raw = prefix(raw, &["please ", "pilot ", "hey pilot "]).unwrap_or(raw);
    let t = normalized(raw);
    let s = t.as_str();
    match s {
        "what do you remember"
        | "what have you saved"
        | "show my pilot memory"
        | "show saved places"
        | "show my saved places"
        | "what have i saved in pilot" => return Some(Command::List),
        "show pending items"
        | "what am i waiting for"
        | "show my pending items"
        | "what am i still waiting on"
        | "what am i waiting on" => return Some(Command::Pending),
        "sync saved places"
        | "sync my saved places"
        | "sync pilot memory"
        | "sync my pilot memory" => return Some(Command::Sync),
        _ => {}
    }
    if let Some(input) = prefix(
        raw,
        &[
            "remember on all my devices ",
            "remember across my devices ",
            "remember across devices ",
            "remember that ",
            "remember ",
        ],
    ) {
        let shared =
            s.starts_with("remember across ") || s.starts_with("remember on all my devices ");
        let input = prefix(input, &["that "]).unwrap_or(input);
        if let Some(rest) = prefix(input, &["this page as ", "this tab as ", "this site as "]) {
            return Some(
                label(rest)
                    .map(|k| Command::Capture(k, shared))
                    .unwrap_or(Command::Tip(NO_VALUE)),
            );
        }
        if let Some(rest) = prefix(
            input,
            &[
                "i am waiting for ",
                "i'm waiting for ",
                "i’m waiting for ",
                "to wait for ",
            ],
        ) {
            return Some(wait(rest, shared));
        }
        let ascii = input.to_ascii_lowercase();
        for split in [" is ", " = ", ": "] {
            if let Some(at) = ascii.find(split) {
                let Some(key) = label(&input[..at]) else {
                    return Some(Command::Tip(NO_VALUE));
                };
                let raw_value = input[at + split.len()..].trim();
                if ["this page", "this tab", "this site"].contains(&normalized(raw_value).as_str())
                {
                    return Some(Command::Capture(key, shared));
                }
                return Some(match value(raw_value) {
                    Ok((kind, value)) => Command::Save {
                        key,
                        value,
                        kind,
                        shared,
                    },
                    Err(message) => Command::Tip(message),
                });
            }
        }
        return Some(Command::Tip("Say “Remember my ticket board is” and a link, or “Remember this tab as my ticket board.”"));
    }
    if let Some(rest) = prefix(
        raw,
        &[
            "wait for an email about ",
            "wait for a message about ",
            "wait for an email from ",
            "wait for a reply from ",
            "wait for an email regarding ",
            "track a wait for ",
            "i am waiting for ",
            "i'm waiting for ",
            "i’m waiting for ",
        ],
    ) {
        return Some(wait(rest, false));
    }
    if let Some(rest) = prefix(
        s,
        &[
            "undo changes to my ",
            "undo change to my ",
            "restore my previous ",
        ],
    ) {
        return Some(
            label(rest)
                .map(Command::Undo)
                .unwrap_or(Command::Tip(NO_VALUE)),
        );
    }
    if let Some(rest) = prefix(s, &["mark "]) {
        let input = rest
            .strip_suffix(" is received")
            .or_else(|| rest.strip_suffix(" as received"))
            .or_else(|| rest.strip_suffix(" received"))
            .or_else(|| rest.strip_suffix(" arrived"));
        if let Some(input) = input {
            return Some(
                label(input)
                    .map(Command::Resolve)
                    .unwrap_or(Command::Tip(NO_VALUE)),
            );
        }
    }
    if let Some(rest) = prefix(
        s,
        &[
            "forget my saved ",
            "forget my ",
            "forget the saved ",
            "forget pilot memory ",
        ],
    ) {
        return Some(
            label(rest)
                .map(Command::Forget)
                .unwrap_or(Command::Tip(NO_VALUE)),
        );
    }
    if let Some(rest) = prefix(
        s,
        &[
            "what do you remember about ",
            "what did i save as ",
            "recall my ",
            "show my saved ",
            "where is my ",
            "where's my ",
            "what is my saved ",
            "what's my saved ",
        ],
    ) {
        return Some(
            label(rest)
                .map(Command::Recall)
                .unwrap_or(Command::Tip(NO_VALUE)),
        );
    }
    if let Some(rest) = prefix(s, &["what's my ", "what is my "]) {
        if named(rest) {
            return label(rest).map(Command::Recall);
        }
    }
    if let Some(rest) = prefix(
        s,
        &[
            "take me to my ",
            "go to my ",
            "open my ",
            "show me my ",
            "take me to the ",
            "open the ",
            "go to the ",
            "open saved ",
        ],
    ) {
        let key = rest.strip_suffix(" please").unwrap_or(rest);
        if (named(key) || s.starts_with("open saved "))
            && !key
                .split_whitespace()
                .any(|p| matches!(p, "then" | "and" | "instead" | "actually" | "don't" | "not"))
        {
            return label(key).map(Command::Open);
        }
    }
    None
}
fn wait(rest: &str, shared: bool) -> Command {
    let Some(key) = label(rest) else {
        return Command::Tip("Give this wait a short name, like “the shipping quote.”");
    };
    if !clean(rest) || rest.contains('@') || rest.contains("://") {
        return Command::Tip(NO_VALUE);
    }
    Command::Save {
        key,
        value: rest.to_owned(),
        kind: Kind::Waiting,
        shared,
    }
}
fn present(title: &str, body: &str) -> Value {
    json!({"phase":"saved_item","title":title,"body":body})
}

pub fn handle(root: &Path, raw: &str, owner: bool, final_input: bool) -> Option<Value> {
    let start = raw
        .trim_start()
        .split_whitespace()
        .next()?
        .trim_end_matches([',', ':'])
        .to_ascii_lowercase();
    if !matches!(
        start.as_str(),
        "please"
            | "pilot"
            | "hey"
            | "remember"
            | "forget"
            | "mark"
            | "undo"
            | "restore"
            | "what"
            | "what's"
            | "what’s"
            | "where"
            | "where's"
            | "where’s"
            | "open"
            | "go"
            | "take"
            | "show"
            | "recall"
            | "wait"
            | "sync"
            | "track"
            | "i'm"
            | "i"
            | "i’m"
    ) {
        return None;
    }
    let command = parse(raw)?;
    // Partial dictation can preview a file search, never write memory.
    if !final_input {
        return Some(Value::Null);
    }
    if !owner {
        return Some(present(
            "Not saved",
            "Use Pilot’s own controls to manage saved items.",
        ));
    }
    // Saving a named bookmark is an explicit user change, like Save draft.
    // Never learn from passive screen history, uncommitted speech or a model.
    if matches!(command, Command::Capture(..))
        && crate::privacy::global()
            .check_frontmost_sensitive()
            .is_some()
    {
        return Some(present("Not saved", "This window is private."));
    }
    let result = match command {
        Command::Tip(tip) => Ok(present("Saved places", tip)),
        Command::Capture(key, shared) => {
            Ok(json!({"phase":"capture_place","label":key,"shared":shared}))
        }
        command => db::apply(root, command),
    };
    Some(result.unwrap_or_else(|reason| present("Check saved places", reason)))
}
pub fn capture(root: &Path, key: &str, url: &str, shared: bool) -> Value {
    if crate::privacy::global()
        .check_frontmost_sensitive()
        .is_some()
    {
        return present("Not saved", "This window is private.");
    }
    let result = (|| {
        let key = label(key).ok_or(NO_VALUE)?;
        let value = approved_address(url)?;
        db::apply(
            root,
            Command::Save {
                key,
                value,
                kind: Kind::Place,
                shared,
            },
        )
    })();
    result.unwrap_or_else(|reason| present("Not saved", reason))
}

fn active(st: &crate::AppState) -> bool {
    st.control.state() == crate::control::RunState::Running
        && !crate::interrupt::global().is_aborted()
}
/// Called by the dedicated SSH peer, never the app's regular MCP server.
/// Only explicitly shared records can travel in either direction.
pub(super) fn receive(st: &crate::AppState, message: &Value) -> Value {
    let id = &message["id"];
    let reply = (|| {
        if !active(st) || std::env::var_os("PILOT_PEER_SESSION").is_none() {
            return Err("This Mac is offline");
        }
        let home = std::env::var_os("HOME").ok_or("No Pilot profile")?;
        let dir = Path::new(&home).join("Library/Application Support/CircuitPaw Pilot");
        let data = message["params"]["envelope"]
            .as_str()
            .ok_or("Missing shared items")?;
        let (envelope, count, conflicts) = exchange(&dir, Some(data))?;
        Ok(json!({"envelope":envelope,"changed":count,"conflicts":conflicts}))
    })();
    match reply {
        Ok(result) => json!({"id":id,"jsonrpc":"2.0","result":result}),
        Err(reason) => json!({"id":id,"jsonrpc":"2.0","error":{"code":-32000,"message":reason}}),
    }
}

fn profile(root: &Path, peer: &str) -> Result<std::path::PathBuf> {
    let index = root.join("pilot-peers.json");
    let info = index
        .symlink_metadata()
        .map_err(|_| "Check the list of linked Macs.")?;
    if !info.is_file() || info.len() > 65000 {
        return Err("Invalid device list.");
    }
    let rows: Value =
        serde_json::from_slice(&std::fs::read(&index).map_err(|_| "Check the device list.")?)
            .map_err(|_| "Cannot read the device list.")?;
    let expected = format!("{}{peer}", super::mesh::PREFIX);
    if peer.is_empty()
        || peer.len() > 25
        || !peer
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        || matches!(peer, "live" | "hub" | "overlay")
        || !rows["nodes"]
            .as_array()
            .is_some_and(|list| list.iter().any(|row| row["url"] == expected))
    {
        return Err("Choose a linked Mac.");
    }
    Ok(index)
}
pub fn connect(
    st: std::sync::Arc<crate::AppState>,
    out: tokio::sync::mpsc::Sender<(u64, Value)>,
    peer: &str,
    explicit: bool,
) {
    let peer = peer.to_owned();
    tokio::spawn(async move {
        let request=async{
            if !active(&st){return Err("Pilot paused.")}
            let index=profile(&st.cfg.dir,&peer)?;
            let (local,_,_)=exchange(&st.cfg.dir,None)?;
            let endpoint=format!("{}{peer}",super::mesh::PREFIX);
            let payload=json!({"jsonrpc":"2.0","id":crate::util::rand_token(12),"method":"circuitpaw/places","params":{"envelope":local}});
            let reply=super::mesh::call(&index,&endpoint,payload,std::time::Duration::from_secs(5)).await?;
            if !active(&st){return Err("Pilot paused.")}
            let data=&reply["result"];
            let items=data["envelope"].as_str().ok_or("Check Pilot on the other Mac.")?;
            let (_,changed,conflicts)=exchange(&st.cfg.dir,Some(items))?;
            Ok((changed+data["changed"].as_u64().unwrap_or(0).min(64) as usize,conflicts.max(data["conflicts"].as_u64().unwrap_or(0).min(64) as usize)))
        }.await;
        let result = match request {
            Ok((_, c)) if c > 0 => present(
                "Check saved names",
                "Both copies were kept. Rename the conflicting item, then sync again.",
            ),
            Ok((count, _)) if explicit => present(
                "Shared places",
                &format!("Checked {peer}. Updated {count}."),
            ),
            Err(why) if explicit => present("Sync unavailable", why),
            _ => return,
        };
        let _ = out.send((u64::MAX, result)).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
    struct Temp(std::path::PathBuf);
    impl Temp {
        fn new() -> Self {
            let dir = std::env::temp_dir()
                .join(format!("pilot-place-test-{}", crate::util::rand_token(10)));
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            Self(dir)
        }
        fn ask(&self, text: &str) -> Value {
            handle(&self.0, text, true, true).unwrap()
        }
        fn transfer(&self, other: &Self) -> Result<(usize, usize)> {
            let (data, _, _) = exchange(&self.0, None)?;
            let (remote, received, conflict) = exchange(&other.0, Some(&data))?;
            let (_, back, c) = exchange(&self.0, Some(&remote))?;
            Ok((received + back, c.max(conflict)))
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn paid_or_unrelated_requests_are_not_bookmarks() {
        for raw in [
            "open my downloads and find the latest report",
            "open Excel",
            "check my mail",
            "what's my screen resolution",
            "send the link to the board",
            "do not remember my ticket board is https://example.invalid",
            "open my ticket board and approve a refund",
            "don't go to my ticket board",
            "open the calculator",
        ] {
            assert_eq!(parse(raw), None, "{raw}")
        }
    }
    #[test]
    fn explicit_edit_read_undo_and_forget() {
        let a = Temp::new();
        let command = "Remember my ticket board is https://tickets.example.invalid/Support";
        assert!(handle(&a.0, command, true, false).unwrap().is_null());
        assert_eq!(
            handle(&a.0, command, false, true).unwrap()["title"],
            "Not saved"
        );
        assert_eq!(fs::read_dir(&a.0).unwrap().count(), 0);
        assert_eq!(a.ask(command)["title"], "Saved on this Mac");
        let file = a.0.join("pilot-places.sqlite3");
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o077, 0);
        assert_eq!(
            a.ask("Go to my ticket board.")["url"],
            "https://tickets.example.invalid/Support"
        );
        a.ask("Remember my ticket board is https://new.example.invalid/kanban");
        assert_eq!(
            a.ask("take me to my ticket board")["url"],
            "https://new.example.invalid/kanban"
        );
        a.ask("Undo changes to my ticket board");
        assert_eq!(
            a.ask("what is my ticket board?")["body"],
            "https://tickets.example.invalid/Support"
        );
        a.ask("forget my ticket board");
        assert_eq!(a.ask("open my ticket board")["phase"], "saved_item");
        assert!(a.ask("show my saved places")["body"]
            .as_str()
            .unwrap()
            .starts_with("No saved"));
    }
    #[test]
    fn speech_punctuation_and_homophones() {
        let a = Temp::new();
        let first = speech("Remember, my meeting places the loading dock.");
        a.ask(&first);
        assert_eq!(a.ask("recall my meeting place")["body"], "the loading dock");
        a.ask(&speech("Remember, my meeting places the service desk."));
        a.ask(&speech("Undue changes to my meeting place."));
        assert_eq!(a.ask("recall my meeting place")["body"], "the loading dock");
        a.ask("Wait for an email about the printer quote.");
        assert_eq!(
            a.ask("Mark, the printer quote is received.")["title"],
            "Marked received"
        );
    }
    #[test]
    fn no_retained_login_or_signed_links() {
        for value in [
            "file:///tmp/a",
            "javascript://host",
            "https://name:pass@example.invalid",
            "https://example.invalid/?t=value",
            "https://example.invalid/LOGIN",
            "https://example.invalid/#code",
            "https://example.invalid/%0Atoken=x",
            "My password is private",
            "my private key",
            "my card token=foo",
            "a\nb",
        ] {
            assert!(
                matches!(
                    parse(&format!("remember my place is {value}")),
                    Some(Command::Tip(_))
                ),
                "{value}"
            );
        }
    }
    #[test]
    fn notes_waiting_and_no_execution_from_data() {
        let local = Temp::new();
        local.ask("remember my action is open Excel");
        assert_eq!(local.ask("recall my action")["body"], "open Excel");
        assert_eq!(local.ask("open saved action")["phase"], "saved_item");
        local.ask("wait for an email about the printer quote");
        assert!(local.ask("what am I waiting for?")["body"]
            .as_str()
            .unwrap()
            .contains("printer quote"));
        assert_eq!(
            local.ask("mark the printer quote received")["title"],
            "Marked received"
        );
        assert_eq!(local.ask("show pending items")["body"], "Nothing pending.");
    }
    #[test]
    fn only_explicit_items_cross_a_private_link() {
        let a = Temp::new();
        let b = Temp::new();
        a.ask("remember my local board is https://private.example.invalid");
        a.ask("remember across devices my service portal is https://help.example.invalid/Home");
        let (transfer, _, _) = exchange(&a.0, None).unwrap();
        assert!(!transfer.contains("private") && !transfer.contains("local board"));
        assert_eq!(a.transfer(&b), Ok((1, 0)));
        assert_eq!(a.transfer(&b), Ok((0, 0)));
        assert_eq!(
            b.ask("take me to my service portal")["url"],
            "https://help.example.invalid/Home"
        );
        assert!(b.ask("go to my local board")["url"].is_null());
        b.ask("forget my service portal");
        assert_eq!(a.transfer(&b), Ok((1, 0)));
        assert!(a.ask("go to my service portal")["url"].is_null());
        assert!(exchange(&a.0, Some(&transfer)).is_ok());
        assert!(a.ask("go to my service portal")["url"].is_null());
    }
    #[test]
    fn conflicting_private_or_concurrent_edits_are_preserved() {
        let a = Temp::new();
        let b = Temp::new();
        a.ask("remember my note is A");
        b.ask("remember across devices my note is B");
        assert_eq!(a.transfer(&b), Ok((0, 1)));
        assert_eq!(a.ask("recall my note")["body"], "A");
        assert_eq!(b.ask("recall my note")["body"], "B");
        a.ask("remember across devices my place is A");
        b.ask("remember across devices my place is B");
        assert_eq!(a.transfer(&b), Ok((0, 2)));
        assert_eq!(a.ask("recall my place")["body"], "A");
        assert_eq!(b.ask("recall my place")["body"], "B");
    }
    #[test]
    fn imported_rows_must_all_be_valid() {
        let a = Temp::new();
        let b = Temp::new();
        a.ask("remember across devices my message is ok");
        let (bytes, _, _) = exchange(&a.0, None).unwrap();
        let mut v: Value = serde_json::from_str(&bytes).unwrap();
        let mut other = v["items"][0].clone();
        other["key"] = json!("unsafe");
        other["shared"] = json!(false);
        v["items"].as_array_mut().unwrap().push(other);
        assert_eq!(
            exchange(&b.0, Some(&v.to_string())),
            Err("Saved items from the other Mac couldn’t be verified.")
        );
        assert_eq!(
            b.ask("show saved places")["body"],
            "No saved places or notes yet."
        );
    }
    #[test]
    fn file_paths_must_stay_private() {
        let a = Temp::new();
        let b = Temp::new();
        symlink(b.0.join("local"), a.0.join("pilot-places.sqlite3")).unwrap();
        assert!(exchange(&a.0, None).is_err());
        assert!(!b.0.join("local").exists());
        assert!(profile(&a.0, "../other").is_err());
    }
}
