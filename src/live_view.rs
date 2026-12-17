//! What is on screen now, per client, and what the last action changed. The model
//! reads this in its request and in every action result instead of asking for a
//! Snapshot before and after.
//!
//! Element ids belong to one client. An element keeps its id from one outline to
//! the next, and an id stops working once a look at its window no longer finds
//! it. Every outline kept here is also delivered to the client, and the one read
//! taken before an action puts the old table back.
use crate::AppState;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

const SETTLE: Duration = Duration::from_millis(900);
/// Reads tried before an action is reported without a look at its window.
const READS_BEFORE_GIVING_UP: u32 = 3;
/// An outline that still looks the same this early may only mean the app has
/// not reacted yet.
const UNCHANGED_FLOOR: Duration = Duration::from_millis(400);
/// A menu choice may start another app, whose window comes well after the menu has gone.
const MENU_FOLLOW: Duration = Duration::from_millis(2000);
/// Most apps have answered by now, so the first look comes this soon.
const FIRST_LOOK: Duration = Duration::from_millis(40);
const POLL: Duration = Duration::from_millis(80);

tokio::task_local! {
    /// Set for an action whose reply nobody reads: the next one need not wait
    /// for the screen to settle so this one can describe it.
    pub static UNREPORTED: ();
}
const FULL_LIMIT: usize = 8_000;
const DELTA_LIMIT: usize = 2_000;
const GONE_LINES: usize = 12;

#[derive(Clone, PartialEq, Debug)]
struct View {
    window: u32,
    title: String,
    lines: Vec<String>,
}

#[derive(Default)]
struct Seat {
    view: Option<View>,
    /// The window this client last looked at or worked in. The view goes when
    /// its ids do; which window they meant does not.
    window: Option<u32>,
    settled: Option<String>,
    /// The reel up to here has been told to this client.
    heard: u64,
    /// Where its last action began, which is where a replay starts.
    from: u64,
}

impl Seat {
    fn title_of(&self, window: u32) -> Option<String> {
        self.view.as_ref().filter(|v| v.window == window).map(|v| v.title.clone())
    }

    fn told(&mut self, next: u64) {
        self.heard = next;
    }
}

fn seats() -> std::sync::MutexGuard<'static, HashMap<String, Seat>> {
    static SEATS: OnceLock<Mutex<HashMap<String, Seat>>> = OnceLock::new();
    SEATS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn client() -> String {
    crate::client::current().map(|c| c.id.clone()).unwrap_or_default()
}

impl View {
    fn parse(window: u32, title: String, snapshot: &str) -> Option<View> {
        let (_, tree) = snapshot.split_once("\nUI Tree:\n")?;
        let lines = tree
            .lines()
            // How deep an element sits can change without the element changing.
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect();
        Some(View { window, title, lines })
    }

    fn count(&self, needle: &str) -> usize {
        let needle = plain(needle);
        if needle.is_empty() {
            return 0;
        }
        std::iter::once(&self.title)
            .chain(&self.lines)
            .map(|l| times(&plain(l), &needle))
            .sum()
    }

    /// Whether this screen has a name or value that reads as `line`, allowing for how
    /// text recognition goes wrong: a letter here and there, an icon beside a label
    /// read as a short word. Whole names only, so "Saved" is not the "Save" button.
    fn still_has(&self, line: &str) -> bool {
        let line = plain(line);
        let read = without_icon(&line);
        std::iter::once(self.title.as_str())
            .chain(self.lines.iter().flat_map(|l| l.split('"').skip(1).step_by(2)))
            .any(|name| reads_as(read, without_icon(&plain(name))))
    }
}

fn without_icon(line: &str) -> &str {
    match line.split_once(' ') {
        Some((first, rest)) if first.len() <= 2 && first.chars().all(char::is_alphabetic) => rest,
        _ => line,
    }
}

/// The same words with at most one wrong, missing or extra letter in every eight.
fn reads_as(read: &str, name: &str) -> bool {
    let (read, name): (Vec<char>, Vec<char>) = (read.chars().collect(), name.chars().collect());
    let allowed = read.len() / 8;
    if read.len().abs_diff(name.len()) > allowed {
        return false;
    }
    let mut row: Vec<usize> = (0..=name.len()).collect();
    for (i, x) in read.iter().enumerate() {
        let mut corner = row[0];
        row[0] = i + 1;
        for (j, y) in name.iter().enumerate() {
            let swapped = corner + usize::from(x != y);
            corner = row[j + 1];
            row[j + 1] = swapped.min(row[j] + 1).min(corner + 1);
        }
    }
    row[name.len()] <= allowed
}

/// Drops what is on one of these screens anyway. A dragged row's ghost is read wrong
/// ("16 butes") and would otherwise be told as a message that vanished.
fn news<'a>(gone: Vec<(u64, String)>, screens: impl Iterator<Item = &'a View> + Clone) -> Vec<(u64, String)> {
    gone.into_iter().filter(|(_, line)| !two_alphabets(line) && !screens.clone().any(|v| v.still_has(line))).collect()
}

/// A word spelled with both Latin and Cyrillic letters is a reading mistake, never a message.
fn two_alphabets(line: &str) -> bool {
    line.split_whitespace().any(|word| {
        word.chars().any(|c| c.is_ascii_alphabetic()) && word.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c))
    })
}

fn plain(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// "4,917" and "4917" are the same number: apps group digits, people do not.
pub(crate) fn ungrouped(text: &str) -> std::borrow::Cow<'_, str> {
    let bytes = text.as_bytes();
    let digit = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
    let grouping =
        |i: usize| bytes[i] == b',' && i > 0 && digit(i - 1) && (1..=3).all(|n| digit(i + n)) && !digit(i + 4);
    if !(0..bytes.len()).any(grouping) {
        return std::borrow::Cow::Borrowed(text);
    }
    text.char_indices().filter(|&(i, _)| !grouping(i)).map(|(_, c)| c).collect::<String>().into()
}

/// How often the words stand on their own. A match may not start inside a word,
/// and a number has to be the whole number: "Disconnected" does not show
/// "connected", and "73,057,305" does not show "7,305".
fn times(hay: &str, needle: &str) -> usize {
    let (hay, needle) = (ungrouped(hay), ungrouped(needle));
    let (hay, needle) = (hay.as_ref(), needle.as_ref());
    let digit = |c: char| c.is_ascii_digit();
    let (Some(first), Some(last)) = (needle.chars().next(), needle.chars().next_back()) else { return 0 };
    hay.match_indices(needle)
        .filter(|(at, found)| {
            let mut before = hay[..*at].chars().rev();
            let mut after = hay[at + found.len()..].chars();
            let starts = match before.next() {
                Some(c) if digit(first) => !(digit(c) || (matches!(c, ',' | '.') && before.next().is_some_and(digit))),
                Some(c) => !(first.is_ascii_alphabetic() && c.is_ascii_alphabetic()),
                None => true,
            };
            let ends = !digit(last)
                || match after.next() {
                    Some(',' | '.') => !after.next().is_some_and(digit),
                    next => !next.is_some_and(digit),
                };
            starts && ends
        })
        .count()
}

fn clip(text: String) -> String {
    if text.len() <= FULL_LIMIT {
        return text;
    }
    let mut end = FULL_LIMIT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[cut at {FULL_LIMIT} bytes]", &text[..end])
}

fn describe(before: Option<&View>, after: &View, ms: u128) -> String {
    let window = format!("Window: {} | window_handle {}", after.title, after.window);
    let full = || {
        format!(
            "Now: settled {ms} ms after the action. {window}\n{}",
            clip(after.lines.join("\n"))
        )
    };
    let Some(before) = before.filter(|b| b.window == after.window) else {
        return full();
    };
    if before.lines == after.lines {
        return format!("Now: same elements after {ms} ms. Ids unchanged.");
    }
    let old: HashSet<&String> = before.lines.iter().collect();
    let new: HashSet<&String> = after.lines.iter().collect();
    let added: Vec<&str> = after.lines.iter().filter(|l| !old.contains(l)).map(String::as_str).collect();
    let gone: Vec<&str> = before.lines.iter().filter(|l| !new.contains(l)).map(String::as_str).collect();
    let added_text = added.join("\n");
    if added.len() * 10 > after.lines.len() * 3 || added_text.len() > DELTA_LIMIT {
        return full();
    }
    let mut out = format!("Now: settled {ms} ms after the action. {window}\n");
    if !added.is_empty() {
        out.push_str(&format!("New or changed:\n{added_text}\n"));
    }
    if !gone.is_empty() {
        out.push_str(&format!("Gone:\n{}\n", gone[..gone.len().min(GONE_LINES)].join("\n")));
        if gone.len() > GONE_LINES {
            out.push_str(&format!("and {} more\n", gone.len() - GONE_LINES));
        }
    }
    out.push_str("Other ids unchanged.");
    out
}

/// The outline the model is about to be given with its request.
pub fn seen(window: u32, title: String, snapshot: &str) {
    let mut seats = seats();
    if seats.len() > 256 {
        seats.clear();
    }
    let seat = seats.entry(client()).or_default();
    crate::reel::watch(window);
    let mark = crate::reel::mark();
    *seat = Seat { view: View::parse(window, title, snapshot), window: Some(window), settled: None, heard: mark, from: mark };
}

async fn gone_since(mark: u64) -> (Option<Vec<(u64, String)>>, u64) {
    tokio::task::spawn_blocking(move || crate::reel::gone(mark))
        .await
        .unwrap_or_else(|_| (None, mark))
}

fn heard(client: &str) -> u64 {
    seats().get(client).map_or_else(crate::reel::mark, |s| s.heard)
}

/// What showed and went in the watched window since this client last heard.
pub async fn in_between(client: &str) -> Option<String> {
    let (gone, next) = gone_since(heard(client)).await;
    let mut seats = seats();
    let seat = seats.entry(client.to_string()).or_default();
    seat.told(next);
    let gone = gone.map(|g| news(g, seat.view.iter()));
    crate::reel::said(gone.as_deref())
}

/// The outline a look just returned, under the same ids the caller now holds, so
/// the next action can be told only what it changed.
pub async fn kept(window: u32, snapshot: &str) {
    let known = seats().get(&client()).and_then(|s| s.title_of(window));
    let title = match known {
        Some(title) => title,
        None => open_windows()
            .await
            .into_iter()
            .find(|w| w.id == window)
            .map(|w| format!("{} | {}", w.app, w.title))
            .unwrap_or_default(),
    };
    if let Some(view) = View::parse(window, title, snapshot) {
        let mut seats = seats();
        let seat = seats.entry(client()).or_default();
        seat.window = Some(window);
        seat.view = Some(view);
    }
}

/// For the caller's own look at the screen.
pub async fn looked() -> Option<String> {
    let id = client();
    if !seats().contains_key(&id) {
        return None;
    }
    // What flashed by in another window is not about the one just looked at.
    let elsewhere = seats().get(&id).and_then(|s| s.window).is_some_and(|w| !crate::reel::holds(w));
    in_between(&id).await.filter(|_| !elsewhere)
}

/// What came and went from the last action on, in words and in frames.
pub async fn replay(client: &str) -> (Option<String>, Option<(Vec<u8>, String)>) {
    let from = seats().get(client).map_or(0, |s| s.from);
    let (gone, next) = gone_since(from).await;
    seats().entry(client.to_string()).or_default().told(next);
    // Words that could not be read are left to the picture.
    (gone.and_then(|g| crate::reel::said(Some(&g))), frames(client).await)
}

/// The frames of what happened, as one picture, for a model that sees.
pub async fn frames(client: &str) -> Option<(Vec<u8>, String)> {
    let from = seats().get(client).map_or(0, |s| s.from);
    tokio::task::spawn_blocking(move || crate::reel::picture(from)).await.ok().flatten()
}

fn shows(gone: &[(u64, String)], text: &str) -> bool {
    let needle = plain(text);
    gone.iter().any(|(_, line)| times(&plain(line), &needle) > 0)
}

/// How long an `expect` line waits, and how soon a screen that has moved and
/// settled without the words is believed.
const EXPECT_WAIT: Duration = Duration::from_secs(6);
const EXPECT_FLOOR: Duration = Duration::from_secs(2);

/// Words the model had not seen when it wrote the line. Text left over from an
/// earlier job proves nothing.
fn newly(before: Option<&View>, now: &View, text: &str) -> bool {
    now.count(text) > before.map_or(0, |v| v.count(text))
}

/// The control to press for these words: one labelled exactly that, else a
/// button or the like that mentions them. Plain text mentioning them is not one.
fn pick(lines: &[String], text: &str) -> Option<u64> {
    let want = plain(text);
    if want.is_empty() {
        return None;
    }
    let exact = format!("\"{want}\"");
    let pressable = ["button", "link", "menu item", "tab", "check", "radio"];
    let mut best: Option<(u8, u64)> = None;
    for line in lines {
        let Some(id) = line.rsplit_once("[id:").and_then(|(_, rest)| rest.split(']').next()?.parse().ok()) else { continue };
        let line = plain(line);
        if times(&line, &want) == 0 {
            continue;
        }
        let score = 2 * u8::from(line.contains(&exact)) + u8::from(pressable.iter().any(|role| line.contains(role)));
        if score > 0 && best.is_none_or(|(of, _)| score > of) {
            best = Some((score, id));
        }
    }
    best.map(|(_, id)| id)
}

/// Finds the control showing `text`, waiting a moment for it to appear. Reading
/// renumbers controls: call the second value once done with the id, to give the
/// model its own numbers back.
pub async fn control_named(st: &Arc<AppState>, window: Option<u32>, text: &str) -> Option<(u64, impl FnOnce())> {
    let id = client();
    let seated = seats().get(&id).map(|s| s.window).unwrap_or_default();
    let window = window.or(seated);
    let list = front_now().await;
    let front = list.first().map(|w| w.0);
    let app = window.and_then(|aimed| list.iter().find(|w| w.0 == aimed).map(|w| w.1));
    let open: HashSet<u32> = list.iter().map(|w| w.0).collect();
    let store = st.worker.labels_handle();
    let ids = store.read().unwrap_or_else(|e| e.into_inner()).clone();
    let started = Instant::now();
    let restore = move || *store.write().unwrap_or_else(|e| e.into_inner()) = ids;
    loop {
        if let Some(found) = read(st, window, app, front, &open).await.and_then(|v| pick(&v.lines, text)) {
            return Some((found, restore));
        }
        if started.elapsed() >= Duration::from_millis(900) || !pause(Duration::from_millis(120)).await {
            restore();
            return None;
        }
    }
}

/// The act line `expect WORDS`. A miss carries the screen as it is now, so the
/// model does not have to ask for it.
/// `standing` accepts words that were already on screen.
pub async fn expect(st: &Arc<AppState>, window: Option<u32>, text: &str, standing: bool) -> Result<(), String> {
    let id = client();
    let (before, seated) = seats().get(&id).map(|s| (s.view.clone(), s.window)).unwrap_or_default();
    let before = before.filter(|_| !standing);
    let window = window.or(seated);
    let list = front_now().await;
    let front = list.first().map(|w| w.0);
    let app = window.and_then(|aimed| list.iter().find(|w| w.0 == aimed).map(|w| w.1));
    let open: HashSet<u32> = list.iter().map(|w| w.0).collect();
    // Reading renumbers controls; later lines still use the model's numbers.
    let store = st.worker.labels_handle();
    let ids = store.read().unwrap_or_else(|e| e.into_inner()).clone();
    let started = Instant::now();
    let mut last: Option<View> = None;
    let mut wait = POLL;
    loop {
        if !pause(wait).await {
            return Err("stopped".into());
        }
        let now = read(st, window, app, front, &open).await;
        if now.as_ref().is_some_and(|v| newly(before.as_ref(), v, text)) {
            *store.write().unwrap_or_else(|e| e.into_inner()) = ids;
            return Ok(());
        }
        let elapsed = started.elapsed();
        let settled = now.is_some() && now == last && now != before;
        last = now.or(last);
        if elapsed >= EXPECT_WAIT || (settled && elapsed >= EXPECT_FLOOR) {
            break;
        }
        wait = (wait * 2).min(Duration::from_secs(1));
    }
    let ms = started.elapsed().as_millis();
    // They may have shown and gone again between two reads.
    let (gone, next) = gone_since(heard(&id)).await;
    if shows(gone.as_deref().unwrap_or_default(), text) {
        *store.write().unwrap_or_else(|e| e.into_inner()) = ids;
        return Ok(());
    }
    let screen = last.as_ref().map(|v| describe(before.as_ref(), v, ms)).unwrap_or_default();
    let mut seats = seats();
    let seat = seats.entry(id).or_default();
    seat.told(next);
    if let Some(view) = last {
        seat.view = Some(view);
    }
    let flashed = crate::reel::said(gone.as_deref()).unwrap_or_default();
    let stale = if before.as_ref().is_some_and(|v| v.count(text) > 0) { "They were on screen before, so they prove nothing." } else { "" };
    Err(format!("those words did not newly appear in {ms} ms. {stale} {flashed} {screen}"))
}

/// The reply to give the owner, once, when the last action proved itself.
pub fn take_settled(client: &str) -> Option<String> {
    seats().get_mut(client).and_then(|s| s.settled.take())
}

/// What a caller asked of one action, with what was on screen before it.
pub struct Wish {
    window: Option<u32>,
    /// The app that owns that window, so that losing it never lands on another.
    app: Option<i32>,
    front: Option<u32>,
    /// The windows that were open before the action.
    open: HashSet<u32>,
    expect: Option<(String, Option<usize>)>,
    within: Duration,
    then_say: Option<String>,
}

impl Wish {
    /// A copy or a select all changes nothing in the outline: unless words were asked for, there is nothing to wait for.
    pub fn nothing_to_see(&self, result: &str) -> bool {
        (result.contains("[verified: copied]") || result.contains("[verified: selected all]")) && self.expect.is_none() && self.then_say.is_none()
    }

    /// A failed action proves nothing, so there is nothing to expect or to say.
    pub fn unproved(mut self) -> Wish {
        self.expect = None;
        self.then_say = None;
        self
    }
}

/// Pilot's own parameters, removed before the call is recorded or run.
pub struct Asked {
    expect: Option<String>,
    within: Duration,
    then_say: Option<String>,
}

pub fn take(args: &mut Value) -> Asked {
    let Some(map) = args.as_object_mut() else {
        return Asked { expect: None, within: Duration::ZERO, then_say: None };
    };
    let text = |v: Option<Value>| {
        v.and_then(|v| v.as_str().map(str::trim).map(String::from))
            .filter(|s| !s.is_empty())
    };
    let within = map
        .remove("expect_within")
        .and_then(|v| v.as_f64())
        .unwrap_or(3.0)
        .clamp(0.1, 120.0);
    Asked {
        expect: text(map.remove("expect")),
        within: Duration::from_secs_f64(within),
        then_say: text(map.remove("then_say")),
    }
}

fn acts_on_screen(tool: &str, args: &Value) -> bool {
    match tool {
        "Click" | "Type" | "Scroll" | "MultiEdit" | "MultiSelect" | "App" => true,
        // A media key changes nothing on screen, so there is nothing to report.
        "Shortcut" => !crate::safety_gate::extract_shortcut_string(args).is_some_and(|keys| crate::mac::media::key(&keys).is_some()),
        "Move" => args["drag"] == true,
        "Batch" => args["steps"].as_array().is_some_and(|steps| {
            steps
                .iter()
                .any(|s| acts_on_screen(s["tool"].as_str().unwrap_or_default(), &s["args"]))
        }),
        _ => false,
    }
}

/// The window a call names, as a number or as digits.
pub fn handle(args: &Value) -> Option<u32> {
    let value = &args["window_handle"];
    value
        .as_u64()
        .and_then(|w| u32::try_from(w).ok())
        .or_else(|| value.as_str()?.trim().parse().ok())
}

/// Call before the action runs. `None` means this call gets no screen report.
pub async fn begin(st: &Arc<AppState>, tool: &str, args: &Value, asked: Asked) -> Option<Wish> {
    // An element id belongs to a window, whatever is in front by now.
    let seen = seats().get(&client()).and_then(|s| s.window);
    let label = args["label"].as_u64().and_then(|l| usize::try_from(l).ok());
    let aimed = handle(args).or_else(|| window_of(st, label?, seen));
    // Start looking before anything moves, so the first change is not missed.
    if tool == "Snapshot" || (tool != "App" && acts_on_screen(tool, args)) {
        let seated = || seats().get(&client()).and_then(|s| s.window);
        match aimed.or_else(seated) {
            Some(window) => crate::reel::watch(window),
            None => crate::reel::watch(front_now().await.first().map_or(0, |w| w.0)),
        }
    }
    if UNREPORTED.try_with(|_| ()).is_ok() {
        return None;
    }
    // The caller's own Snapshot renumbers its ids, so the kept view no longer matches them.
    if tool == "Snapshot" {
        let mark = crate::reel::mark();
        let mut seats = seats();
        let seat = seats.entry(client()).or_insert_with(|| Seat { heard: mark, from: mark, ..Seat::default() });
        seat.view = None;
        // Ids from a look at the whole desktop belong to no one window.
        seat.window = aimed;
    }
    let in_batch = crate::action_journal::ACTIVE_BATCH_ID
        .try_with(Option::is_some)
        .unwrap_or(false);
    if !in_batch && acts_on_screen(tool, args) {
        let mark = crate::reel::mark();
        seats().entry(client()).or_insert_with(|| Seat { heard: mark, ..Seat::default() }).from = mark;
    }
    // A measurement switch for the harness, to compare before and after on one build.
    if in_batch || !acts_on_screen(tool, args) || std::env::var("PILOT_LIVE").as_deref() == Ok("0") {
        return None;
    }
    // A switch of app has no target window yet. Otherwise it is the one the ids came from.
    let window = aimed.or_else(|| (tool != "App").then(|| seats().get(&client())?.window)?);
    let list = front_now().await;
    let front = list.first().map(|w| w.0);
    let app = window
        .and_then(|aimed| list.iter().find(|w| w.0 == aimed).map(|w| w.1))
        // A sandboxed dialog's elements belong to a helper with no window of its own.
        .or_else(|| {
            let pid = st.worker.labels_snapshot().get(label?)?.el.as_ref()?.pid();
            list.iter().any(|w| w.1 == pid).then_some(pid)
        });
    let open: HashSet<u32> = list.iter().map(|w| w.0).collect();
    let expect = match asked.expect {
        None => None,
        Some(text) => {
            let store = st.worker.labels_handle();
            let ids = store.read().unwrap_or_else(|e| e.into_inner()).clone();
            let before = read(st, window, app, front, &open).await.map(|v| v.count(&text));
            *store.write().unwrap_or_else(|e| e.into_inner()) = ids;
            Some((text, before))
        }
    };
    Some(Wish { window, app, front, open, expect, within: asked.within, then_say: asked.then_say })
}

/// The window an element id lands in. The ids came from the window this client
/// was last shown. A sheet's elements name the window behind it as their own, so
/// where the element lies is asked before what it says of itself.
fn window_of(st: &Arc<AppState>, label: usize, seen: Option<u32>) -> Option<u32> {
    let labels = st.worker.labels_snapshot();
    let item = labels.get(label)?;
    let (x, y) = item.pt;
    let holds = |id: &u32| {
        crate::mac::sys::visible_window(*id).is_some_and(|w| {
            x >= w.rect.left && x < w.rect.right && y >= w.rect.top && y < w.rect.bottom
        })
    };
    seen.filter(holds).or_else(|| {
        let el = item.el.as_ref()?;
        crate::mac::sys::window_under(el.pid(), x, y).map(|w| w.0).or_else(|| el.window_id())
    })
}

async fn open_windows() -> Vec<crate::mac::sys::Win> {
    tokio::task::spawn_blocking(crate::pilot::operator::windows)
        .await
        .unwrap_or_default()
}

/// `Look record_seconds`: keep one window on the live stream for a while, then
/// say only what changed: lines that appeared, went, or came and went, and the
/// changed part as frames for a model that sees.
pub async fn watch_for(window: Option<&str>, secs: f64) -> Result<(String, Option<Vec<u8>>), String> {
    let open = open_windows().await;
    let found = match window {
        Some(query) => named(&open, query),
        None => open.first(),
    };
    let Some(found) = found else {
        return Err(format!("No window matches {:?} to watch.", window.unwrap_or("the front one")));
    };
    let (id, name) = (found.id, format!("{} | {} | window_handle {}", found.app, found.title, found.id));
    let secs = secs.clamp(0.5, 60.0);
    crate::reel::watch(id);
    // The first frame, so that what changes can be told from what was there.
    let ready = Instant::now() + Duration::from_millis(1500);
    while !crate::reel::holds(id) {
        if Instant::now() >= ready {
            return Err(format!("No frame of {name} arrived. {}", crate::reel::account()));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mark = crate::reel::mark();
    let end = Instant::now() + Duration::from_secs_f64(secs);
    let before = tokio::task::spawn_blocking(crate::reel::words_now).await.ok().flatten();
    while Instant::now() < end {
        let left = end.saturating_duration_since(Instant::now());
        tokio::time::sleep(left.min(Duration::from_millis(500))).await;
        if crate::interrupt::global().is_aborted() {
            return Err("Stopped before the watch finished.".into());
        }
        // Watching lapses after a while of no use.
        crate::reel::watch(id);
    }
    let (gone, sheet, after) = tokio::task::spawn_blocking(move || {
        (crate::reel::gone(mark).0, crate::reel::picture(mark), crate::reel::words_now())
    })
    .await
    .map_err(|e| format!("watch: {e}"))?;
    let mut told = vec![format!("Watched {name} for {secs:.1} s on the live stream.")];
    let quoted = |lines: Vec<String>| lines.iter().map(|l| format!("\"{l}\"")).collect::<Vec<_>>().join(", ");
    match (before, after) {
        (Some(before), Some(after)) => {
            for (label, lines) in [
                ("Appeared", crate::reel::new_lines(&before, &after)),
                ("Gone", crate::reel::new_lines(&after, &before)),
            ] {
                if !lines.is_empty() {
                    told.push(format!("{label}: {}", quoted(lines)));
                }
            }
        }
        _ => told.push("Its words could not be read in time.".into()),
    }
    if let Some(line) = crate::reel::said(gone.as_deref()) {
        told.push(line.replace("since your last look", "while watching"));
    }
    let picture = sheet.map(|(jpeg, caption)| {
        told.push(caption);
        jpeg
    });
    if picture.is_none() && told.len() == 1 {
        told.push("Nothing changed on it.".into());
    }
    Ok((told.join("\n"), picture))
}

/// The window whose number, title or app name this is.
fn exactly<'a>(open: &'a [crate::mac::sys::Win], query: &str) -> Option<&'a crate::mac::sys::Win> {
    let wanted = query.trim().to_lowercase();
    let same = |text: &str| text.to_lowercase() == wanted;
    open.iter().find(|w| w.id.to_string() == wanted || same(&w.title) || same(&w.app))
}

/// The window a number, title or app name means: an exact one before a partial.
fn named<'a>(open: &'a [crate::mac::sys::Win], query: &str) -> Option<&'a crate::mac::sys::Win> {
    let wanted = query.trim().to_lowercase();
    let holds = |text: &str| text.to_lowercase().contains(&wanted);
    exactly(open, query).or_else(|| open.iter().find(|w| holds(&w.title) || holds(&w.app)))
}

/// A window may be named where a number is asked for. A name that matches none
/// is said so: reading the whole desktop instead costs thousands of tokens and
/// answers nothing.
pub async fn number_the_window(tool: &str, args: &mut Value) -> Result<(), String> {
    let Some(name) = args["window_handle"].as_str().map(str::trim).filter(|s| !s.is_empty() && s.parse::<u32>().is_err()).map(str::to_string) else {
        return Ok(());
    };
    let open = open_windows().await;
    // An app named in full that has only a menu bar item is meant, not a window
    // that mentions it in its title. Reading it means reading its menu.
    let menu_bar = (exactly(&open, &name).is_none() && tool == "Snapshot" && crate::privacy::global().match_sensitive_name(&name).is_none())
        .then(|| crate::mac::ax::pids_named(&name).into_iter().find(|p| crate::mac::ax::has_status_item(*p)))
        .flatten();
    if let (Some(pid), Some(args)) = (menu_bar, args.as_object_mut()) {
        args.remove("window_handle");
        args.insert("status_pid".into(), Value::from(pid));
        return Ok(());
    }
    let Some(window) = named(&open, &name) else {
        return Err(format!("No window is named {name:?}. Pass a window_handle number from the window list."));
    };
    args["window_handle"] = Value::from(window.id);
    Ok(())
}

/// Open windows front first, as (window, app).
async fn front_now() -> Vec<(u32, i32)> {
    open_windows().await.iter().map(|w| (w.id, w.pid)).collect()
}

/// A window of another app that turned up in front during the action: the action
/// may have opened it, or someone else did.
async fn arrived(wish: &Wish) -> Option<(u32, String)> {
    let app = wish.app?;
    let list = open_windows().await;
    let front = list.first()?;
    (front.pid != app && !wish.open.contains(&front.id))
        .then(|| (front.id, format!("{} | {} | window_handle {}", front.app, front.title, front.id)))
}

/// Set when the app an action was aimed at has nothing left on screen.
async fn closed(app: Option<i32>) -> Option<String> {
    let app = app?;
    let list = open_windows().await;
    if list.iter().any(|w| w.pid == app) {
        return None;
    }
    let front = list.first()?;
    Some(format!(
        "The window closed and its app has none left open. In front now: {} | {} | window_handle {}.\n",
        front.app, front.title, front.id
    ))
}

/// Which window an action's result is about: a dialog or other window its app
/// brought up, else the one it was aimed at, else what that app still shows.
/// Another app's windows are never read in its place (see `arrived`). `open` is
/// front first, as (window, app). `None` means the app shows nothing now.
fn follow(open: &[(u32, i32)], aimed: Option<u32>, app: Option<i32>, was_front: Option<u32>, before: &HashSet<u32>) -> Option<u32> {
    let &(front, front_app) = open.first()?;
    let new = |w: &&(u32, i32)| !before.contains(&w.0);
    let here = aimed.and_then(|a| open.iter().find(|w| w.0 == a));
    let Some(app) = here.map(|w| w.1).or(app) else {
        // Nothing was aimed at, as with a launch: show what it brought.
        return Some(open.iter().find(new).map_or(front, |w| w.0));
    };
    // A dialog, sheet or menu of the same app, wherever it sits.
    if let Some(dialog) = open.iter().filter(new).find(|w| w.1 == app) {
        return Some(dialog.0);
    }
    if was_front != Some(front) && front_app == app {
        return Some(front);
    }
    // A dialog that closed leaves the app's next window.
    here.or_else(|| open.iter().find(|w| w.1 == app)).map(|w| w.0)
}

async fn read(st: &Arc<AppState>, window: Option<u32>, app: Option<i32>, was_front: Option<u32>, before: &HashSet<u32>) -> Option<View> {
    let list = open_windows().await;
    let order: Vec<(u32, i32)> = list.iter().map(|w| (w.id, w.pid)).collect();
    let pick = follow(&order, window, app, was_front, before)?;
    let found = list.iter().find(|w| w.id == pick)?;
    let (id, title) = (found.id, format!("{} | {}", found.app, found.title));
    crate::mac::ax::invalidate_snapshot_cache();
    // Boxed: the outline is itself a tool call.
    let reply = Box::pin(crate::tools::poll_outline(st, id)).await;
    if reply["isError"] == true {
        return None;
    }
    View::parse(id, title, reply["content"][0]["text"].as_str()?)
}

/// False when the owner stopped the run while waiting.
async fn pause(time: Duration) -> bool {
    tokio::select! {
        biased;
        _ = crate::interrupt::global().cancelled() => false,
        _ = tokio::time::sleep(time) => true,
    }
}

/// What an action did to its window, as words for the caller.
pub struct Report {
    pub text: String,
    /// The window's elements are not as they were before the action.
    pub changed: bool,
    /// Another app's window came to the front during the action.
    pub opened: bool,
    /// The caller's `expect` words showed up.
    pub met: bool,
}

/// Elements appeared or went. Only a view from before the action can say.
/// `Some` once a menu that was open in this window has closed. True when nothing else there is
/// news, so whatever was chosen acts elsewhere. A window's own buttons come back with it.
fn menu_closed(before: Option<&View>, now: &View) -> Option<bool> {
    let before = before.filter(|b| b.window == now.window)?;
    let open = |v: &View| v.lines.iter().any(|l| l == "open menu");
    if !open(before) || open(now) {
        return None;
    }
    let old: HashSet<&String> = before.lines.iter().collect();
    let chrome = |l: &str| ["close button", "minimize button", "full screen button", "zoom button"].iter().any(|b| l.contains(b));
    Some(now.lines.iter().all(|l| old.contains(l) || chrome(l)))
}

fn differs(before: Option<&View>, after: &View) -> bool {
    before.is_some_and(|b| b.window != after.window || b.lines != after.lines)
}

/// Call after a successful action. Returns the text to add to its result.
pub async fn report(st: &Arc<AppState>, wish: Wish) -> Option<Report> {
    let id = client();
    let before = seats().get(&id).and_then(|s| s.view.clone());
    let started = Instant::now();
    let mut met = false;
    let mut last: Option<View> = None;
    let mut wait = FIRST_LOOK;
    let mut reads = 0;
    loop {
        if !pause(wait).await {
            return None;
        }
        reads += 1;
        let mut now = read(st, wish.window, wish.app, wish.front, &wish.open).await;
        let mut opening = false;
        if let Some(elsewhere) = now.as_ref().and_then(|v| menu_closed(before.as_ref(), v)) {
            match arrived(&wish).await {
                Some((window, _)) => now = read(st, Some(window), None, wish.front, &wish.open).await.or(now),
                None => opening = elsewhere && started.elapsed() < MENU_FOLLOW,
            }
        }
        let elapsed = started.elapsed();
        match &wish.expect {
            Some((text, count)) => {
                // Only what the action produced counts: text already there proves nothing.
                met = matches!((&now, count), (Some(v), Some(c)) if v.count(text) > *c);
                if now.is_some() {
                    last = now;
                }
                if met || elapsed >= wish.within {
                    break;
                }
                wait = (wait * 2).min(Duration::from_secs(1));
            }
            None => {
                wait = POLL;
                let quiet = now.is_some() && now == last;
                let changed = now != before;
                last = now;
                let ended = last.is_none() && elapsed >= UNCHANGED_FLOOR && closed(wish.app).await.is_some();
                // One read that failed on a busy app can use up the whole wait.
                let late = elapsed >= SETTLE && (last.is_some() || reads >= READS_BEFORE_GIVING_UP);
                if !opening && ((quiet && (changed || elapsed >= UNCHANGED_FLOOR)) || ended || late) {
                    break;
                }
            }
        }
    }
    let ms = started.elapsed().as_millis();
    let (gone, next) = gone_since(heard(&id)).await;
    let flashed = wish.expect.as_ref().is_some_and(|(text, _)| !met && shows(gone.as_deref().unwrap_or_default(), text));
    met |= flashed;
    let mut out = String::new();
    if let Some((text, count)) = &wish.expect {
        let already = matches!((&last, count), (Some(v), Some(c)) if *c > 0 && v.count(text) == *c);
        out = if flashed {
            "Expect: that text showed and is gone again.\n".into()
        } else if met {
            format!("Expect: seen after {ms} ms.\n")
        } else if already {
            "Expect: that text was already on screen before the action.\n".into()
        } else {
            format!("Expect: not seen after {ms} ms.\n")
        };
    }
    let mut note = String::new();
    if let Some((window, name)) = arrived(&wish).await {
        // An action that left its own window alone may have opened this one.
        let shown = last.as_ref().is_some_and(|v| v.window == window);
        let quiet = !met && !shown && !last.as_ref().is_some_and(|v| differs(before.as_ref(), v));
        let seen = match quiet {
            true => read(st, Some(window), None, wish.front, &wish.open).await,
            false => None,
        };
        match seen {
            Some(view) => {
                met = wish.expect.as_ref().is_some_and(|(text, _)| view.count(text) > 0);
                note = "A new window is in front.\n".into();
                last = Some(view);
            }
            None if shown => note = "A new window is in front.\n".into(),
            None => note = format!("Also new in front: {name}. Snapshot it if this action opened it.\n"),
        }
    }
    let gone = gone.map(|g| news(g, before.iter().chain(last.iter())));
    let told = crate::reel::said(gone.as_deref());
    // Asked before the seats are locked, which no await may cross.
    let closed = match last {
        None => closed(wish.app).await,
        Some(_) => None,
    };
    let mut seats = seats();
    let seat = seats.entry(id).or_default();
    seat.told(next);
    let Some(view) = last else {
        let changed = told.is_some() || closed.is_some();
        match closed {
            Some(line) => out.push_str(&line),
            None => out.push_str("The app has not answered yet. Look at its window again in a moment.\n"),
        }
        out.push_str(told.as_deref().unwrap_or_default());
        return (!out.is_empty()).then_some(Report { text: out, changed, opened: false, met });
    };
    // Another app's window is no proof that the action did anything.
    let changed = told.is_some() || (note.is_empty() && differs(before.as_ref(), &view));
    let opened = !note.is_empty() && note.starts_with("A new window");
    out.push_str(&note);
    out.push_str(&describe(before.as_ref(), &view, ms));
    if let Some(told) = told {
        out.push('\n');
        out.push_str(&told);
    }
    // Follow whatever the action brought forward.
    crate::reel::watch(view.window);
    seat.window = Some(view.window);
    seat.view = Some(view);
    seat.settled = if met { wish.then_say } else { None };
    Some(Report { text: out, changed, opened, met })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_media_key_reports_no_screen() {
        for keys in ["playpause", "nexttrack", "VolumeUp"] {
            assert!(!acts_on_screen("Shortcut", &json!({"shortcut": keys})), "{keys}");
        }
        assert!(acts_on_screen("Shortcut", &json!({"shortcut": "cmd+t"})));
    }
    #[test]
    fn a_misread_name_still_on_screen_did_not_vanish() {
        let tree = "h\nUI Tree:\n(1,2) text field  [id:1]  [value:\"export-a.csv\"]\n(1,3) text \"Today at 1:19 AM\"\n(1,4) text \"16 bytes\"\n(1,5) outline row \"Shared\"\n(1,6) button \"Save\"\n(1,7) text \"Deleted Items\"";
        let view = View::parse(1, "Finder | sorting".into(), tree).unwrap();
        let lines = ["a export-a.csv", "Todav at 1:18 AM", "16 butes", "So Shared", "L\u{0425}\u{042f}t", "Saved", "Deleted", "Could not move the file"];
        let gone = lines.iter().map(|l| (0, l.to_string())).collect();
        let left: Vec<String> = news(gone, std::iter::once(&view)).into_iter().map(|g| g.1).collect();
        assert_eq!(left, ["Saved", "Deleted", "Could not move the file"]);
    }

    /// The whole outline, not only what changed.
    fn is_whole(reply: &str) -> bool {
        reply.contains("Window: ") && !reply.contains("New or changed:") && !reply.contains("same elements")
    }

    fn view(window: u32, tree: &str) -> View {
        View::parse(window, "App | Page".into(), &format!("Cursor: (1, 2)\n\nUI Tree:\n{tree}")).unwrap()
    }

    #[test]
    fn tree_drawing_and_header_are_not_content() {
        let a = view(1, " button \"Save\" [id:1]\n");
        let b = view(1, "  button \"Save\" [id:1]\n text \"Saved\"\n");
        assert_eq!(a.lines, ["button \"Save\" [id:1]"]);
        assert_eq!(b.lines[0], a.lines[0]);
        assert!(View::parse(1, String::new(), "no tree here").is_none());
    }

    #[test]
    fn a_closed_menu_says_whether_anything_here_is_news() {
        let open = view(1, "button \"Save\" [id:1]\nopen menu\n menu item \"About\" [id:2]\n");
        assert_eq!(menu_closed(Some(&open), &view(1, "button \"Save\" [id:1]\n close button [id:3]\n")), Some(true));
        assert_eq!(menu_closed(Some(&open), &view(1, "button \"Save\" [id:1]\ntext \"Saved\"\n")), Some(false));
        assert_eq!(menu_closed(Some(&open), &view(2, "button \"Save\" [id:1]\n")), None, "another window is shown");
        assert_eq!(menu_closed(Some(&open), &open), None, "still open");
        assert_eq!(menu_closed(None, &open), None);
    }

    #[test]
    fn a_small_change_is_a_delta_and_a_big_one_replaces_the_view() {
        let ten: String = (1..=10).map(|n| format!("button \"b{n}\" [id:{n}]\n")).collect();
        let a = view(1, &ten);
        assert!(describe(Some(&a), &a, 5).starts_with("Now: same elements"));
        let b = view(1, &format!("{ten}text \"Saved\"\n"));
        let delta = describe(Some(&a), &b, 5);
        assert!(delta.contains("New or changed:\ntext \"Saved\""), "{delta}");
        assert!(delta.ends_with("Other ids unchanged."));
        assert!(is_whole(&describe(Some(&a), &view(1, "text \"Other page\"\n"), 5)));
        assert!(is_whole(&describe(Some(&a), &view(2, &ten), 5)));
        assert!(is_whole(&describe(None, &a, 5)));
    }

    #[test]
    fn a_change_is_only_claimed_against_a_view_from_before() {
        let a = view(1, "text \"Draft\"\n");
        assert!(!differs(None, &a));
        assert!(!differs(Some(&a), &a));
        assert!(differs(Some(&a), &view(1, "text \"Saving\"\n")));
    }

    #[test]
    fn only_words_that_are_new_meet_an_expect() {
        let old = view(1, "text \"Saved\"\n");
        assert!(!newly(Some(&old), &old, "saved"));
        assert!(newly(Some(&old), &view(1, "text \"Saved\"\ntext \"Saved\"\n"), "saved"));
        assert!(newly(None, &old, "saved"));
        assert!(!newly(None, &old, "  "));
    }

    #[test]
    fn a_report_follows_a_dialog_but_not_another_app_barging_in() {
        let before: HashSet<u32> = [1, 2, 9].into();
        let (mine, other) = ((2, 20), (9, 90));
        let at = |open: &[(u32, i32)], aimed, was_front| follow(open, aimed, aimed.map(|_| 20), was_front, &before);
        // Another app is in front, or comes forward by itself: stay.
        assert_eq!(at(&[other, mine], Some(2), Some(9)), Some(2));
        assert_eq!(at(&[other, mine], Some(2), Some(2)), Some(2));
        // The same app's dialog, even while another app covers it.
        assert_eq!(at(&[other, (3, 20), mine], Some(2), Some(9)), Some(3));
        // Another app's new window in front is named, not read in its place.
        assert_eq!(at(&[(4, 40), mine], Some(2), Some(2)), Some(2));
        // Another window of the same app brought forward.
        assert_eq!(at(&[(1, 20), mine], Some(2), Some(2)), Some(1));
        // A dialog closed: back to its app, not to whoever is in front.
        assert_eq!(at(&[other, (1, 20)], Some(2), Some(9)), Some(1));
        // The app shows nothing any more: nobody else's window is read in its place.
        assert_eq!(at(&[other], Some(2), Some(9)), None);
        // Nothing was aimed at.
        assert_eq!(at(&[other, (5, 50)], None, Some(9)), Some(5));
    }

    #[test]
    fn expected_words_have_to_stand_on_their_own() {
        assert_eq!(times("text \"disconnected\"", "connected"), 0);
        assert_eq!(times("value 73,057,305", "7,305"), 0);
        assert_eq!(times("value 15", "5"), 0);
        assert_eq!(times("value 5,826", "5826"), 1);
        assert_eq!(times("value 73,057,305", "7305"), 0);
        assert_eq!(times("rows 1,2,3", "12"), 0);
        assert_eq!(times("total $5.00", "5"), 0);
        assert_eq!(times("text \"7,305\"", "7,305"), 1);
        assert_eq!(times("saved. 3 rows, 7,305.", "saved"), 1);
        assert_eq!(times("saved. 3 rows, 7,305.", "3 row"), 1);
        assert_eq!(times("saved. 3 rows, 7,305.", "7,305"), 1);
        assert_eq!(times("ファイルを保存", "保存"), 1);
    }

    #[test]
    fn words_pick_the_control_not_the_text_about_it() {
        let lines: Vec<String> = [
            "text \"Replace the file?\" [id:1]",
            "button \"Keep Both\" [id:2]",
            "button \"Replace\" [id:3]",
        ].map(String::from).to_vec();
        assert_eq!(pick(&lines, "replace"), Some(3));
        assert_eq!(pick(&lines, "keep"), Some(2));
        assert_eq!(pick(&lines, "the file"), None);
        assert_eq!(pick(&lines, ""), None);
    }

    #[test]
    fn counting_ignores_case_and_spacing() {
        let a = view(1, "text \"Order   SHIPPED\"\n");
        assert_eq!(a.count("order shipped"), 1);
        assert_eq!(a.count("page"), 1);
        assert_eq!(a.count("  "), 0);
    }

    #[test]
    fn own_parameters_leave_the_call() {
        let mut args = json!({"label":3,"expect":"Saved","expect_within":500,"then_say":"Done."});
        let asked = take(&mut args);
        assert_eq!(args, json!({"label":3}));
        assert_eq!(asked.expect.as_deref(), Some("Saved"));
        assert_eq!(asked.within, Duration::from_secs(120));
        assert_eq!(asked.then_say.as_deref(), Some("Done."));
    }
}
