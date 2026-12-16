//! What is on screen now, per client, and what the last action changed. The model
//! reads this in its request and in every action result instead of asking for a
//! Snapshot before and after.
//!
//! Element ids belong to one client and are renumbered by each outline that
//! client takes. So every outline kept here is also delivered to the client, and
//! the one read taken before an action puts the old ids back.
use crate::AppState;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

const SETTLE: Duration = Duration::from_millis(900);
/// An outline that still looks the same this early may only mean the app has
/// not reacted yet.
const UNCHANGED_FLOOR: Duration = Duration::from_millis(400);
const POLL: Duration = Duration::from_millis(120);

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
    settled: Option<String>,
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
            // The drawing of the tree changes when a sibling appears. The element does not.
            .map(|l| l.trim_start_matches([' ', '│', '├', '└', '─']).trim_end())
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
            .map(|l| plain(l).matches(&needle).count())
            .sum()
    }
}

fn plain(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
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
            "Now: settled {ms} ms after the action. All earlier ids are void. {window}\n{}",
            clip(after.lines.join("\n"))
        )
    };
    let Some(before) = before.filter(|b| b.window == after.window) else {
        return full();
    };
    if before.lines == after.lines {
        return format!("Now: no change seen in {ms} ms. Ids unchanged.");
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
    *seat = Seat { view: View::parse(window, title, snapshot), settled: None };
}

/// The reply to give the owner, once, when the last action proved itself.
pub fn take_settled(client: &str) -> Option<String> {
    seats().get_mut(client).and_then(|s| s.settled.take())
}

/// What a caller asked of one action, with what was on screen before it.
pub struct Wish {
    window: Option<u32>,
    front: Option<u32>,
    expect: Option<(String, Option<usize>)>,
    within: Duration,
    then_say: Option<String>,
}

impl Wish {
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
        "Click" | "Type" | "Shortcut" | "Scroll" | "MultiEdit" | "MultiSelect" | "App" => true,
        "Move" => args["drag"] == true,
        "Batch" => args["steps"].as_array().is_some_and(|steps| {
            steps
                .iter()
                .any(|s| acts_on_screen(s["tool"].as_str().unwrap_or_default(), &s["args"]))
        }),
        _ => false,
    }
}

/// Call before the action runs. `None` means this call gets no screen report.
pub async fn begin(st: &Arc<AppState>, tool: &str, args: &Value, asked: Asked) -> Option<Wish> {
    if UNREPORTED.try_with(|_| ()).is_ok() {
        return None;
    }
    // The caller's own Snapshot renumbers its ids, so the kept view no longer matches them.
    if tool == "Snapshot" {
        if let Some(seat) = seats().get_mut(&client()) {
            seat.view = None;
        }
    }
    let in_batch = crate::action_journal::ACTIVE_BATCH_ID
        .try_with(Option::is_some)
        .unwrap_or(false);
    // A measurement switch for the harness, to compare before and after on one build.
    if in_batch || !acts_on_screen(tool, args) || std::env::var("PILOT_LIVE").as_deref() == Ok("0") {
        return None;
    }
    let aimed = args["window_handle"]
        .as_u64()
        .and_then(|w| u32::try_from(w).ok());
    // A switch of app has no target window yet. Otherwise it is the one the ids came from.
    let window = aimed.or_else(|| {
        let seats = seats();
        (tool != "App").then(|| seats.get(&client())?.view.as_ref().map(|v| v.window))?
    });
    let front = front_now().await;
    let expect = match asked.expect {
        None => None,
        Some(text) => {
            let store = st.worker.labels_handle();
            let ids = store.read().unwrap_or_else(|e| e.into_inner()).clone();
            let before = read(st, window, front).await.map(|v| v.count(&text));
            *store.write().unwrap_or_else(|e| e.into_inner()) = ids;
            Some((text, before))
        }
    };
    Some(Wish { window, front, expect, within: asked.within, then_say: asked.then_say })
}

async fn open_windows() -> Vec<crate::mac::sys::Win> {
    tokio::task::spawn_blocking(crate::pilot::operator::windows)
        .await
        .unwrap_or_default()
}

async fn front_now() -> Option<u32> {
    open_windows().await.first().map(|w| w.id)
}

/// Whatever the action brought forward, else the window it was aimed at.
async fn read(st: &Arc<AppState>, window: Option<u32>, was_front: Option<u32>) -> Option<View> {
    let list = open_windows().await;
    let front = list.first()?;
    let found = window
        .filter(|_| was_front == Some(front.id))
        .and_then(|id| list.iter().find(|w| w.id == id))
        .unwrap_or(front);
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

/// Call after a successful action. Returns the text to add to its result.
pub async fn report(st: &Arc<AppState>, wish: Wish) -> Option<String> {
    let id = client();
    let before = seats().get(&id).and_then(|s| s.view.clone());
    let started = Instant::now();
    let mut met = false;
    let mut last: Option<View> = None;
    let mut wait = POLL;
    loop {
        if !pause(wait).await {
            return None;
        }
        let now = read(st, wish.window, wish.front).await;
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
                let quiet = now.is_some() && now == last;
                let changed = now != before;
                last = now;
                if (quiet && (changed || elapsed >= UNCHANGED_FLOOR)) || elapsed >= SETTLE {
                    break;
                }
            }
        }
    }
    let ms = started.elapsed().as_millis();
    let mut out = String::new();
    if let Some((text, count)) = &wish.expect {
        let already = matches!((&last, count), (Some(v), Some(c)) if *c > 0 && v.count(text) == *c);
        out = if met {
            format!("Expect: seen after {ms} ms.\n")
        } else if already {
            "Expect: that text was already on screen before the action.\n".into()
        } else {
            format!("Expect: not seen after {ms} ms.\n")
        };
    }
    let Some(view) = last else {
        return (!out.is_empty()).then_some(out);
    };
    out.push_str(&describe(before.as_ref(), &view, ms));
    let mut seats = seats();
    let seat = seats.entry(id).or_default();
    seat.view = Some(view);
    seat.settled = if met { wish.then_say } else { None };
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn view(window: u32, tree: &str) -> View {
        View::parse(window, "App | Page".into(), &format!("Cursor: (1, 2)\n\nUI Tree:\n{tree}")).unwrap()
    }

    #[test]
    fn tree_drawing_and_header_are_not_content() {
        let a = view(1, "└── button \"Save\" [id:1]\n");
        let b = view(1, "├── button \"Save\" [id:1]\n└── text \"Saved\"\n");
        assert_eq!(a.lines, ["button \"Save\" [id:1]"]);
        assert_eq!(b.lines[0], a.lines[0]);
        assert!(View::parse(1, String::new(), "no tree here").is_none());
    }

    #[test]
    fn a_small_change_is_a_delta_and_a_big_one_replaces_the_view() {
        let ten: String = (1..=10).map(|n| format!("button \"b{n}\" [id:{n}]\n")).collect();
        let a = view(1, &ten);
        assert!(describe(Some(&a), &a, 5).starts_with("Now: no change seen"));
        let b = view(1, &format!("{ten}text \"Saved\"\n"));
        let delta = describe(Some(&a), &b, 5);
        assert!(delta.contains("New or changed:\ntext \"Saved\""), "{delta}");
        assert!(delta.ends_with("Other ids unchanged."));
        assert!(describe(Some(&a), &view(1, "text \"Other page\"\n"), 5).contains("All earlier ids are void"));
        assert!(describe(Some(&a), &view(2, &ten), 5).contains("All earlier ids are void"));
        assert!(describe(None, &a, 5).contains("All earlier ids are void"));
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
