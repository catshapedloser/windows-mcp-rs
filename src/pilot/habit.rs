//! Repeat jobs with no model.
//!
//! A job that went cleanly is remembered as the steps it took, and the same
//! words run those steps again. So do words where only a number changed, when
//! the job typed that number and then saw it. Memory only: gone when Pilot quits.
//! Anything that cannot be run again exactly leaves no habit at all: a click on
//! a screen position, typed words she never said, a countdown, a failed step.

use crate::{client::Client, AppState};
use serde_json::{json, Map, Value};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// A control by what it is, so it can be found again on a new reading.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Anchor {
    pub kind: String,
    pub name: String,
    pub pid: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Move {
    tool: String,
    args: Value,
    anchor: Option<Anchor>,
    /// The app the move was aimed at, filled in when the job is kept.
    app: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct Habit {
    words: String,
    /// The app in front when it was asked. None when the job opens its own.
    front: Option<String>,
    moves: Vec<Move>,
    /// What showed on screen once the job was done.
    proof: Option<String>,
    /// The words this copy was borrowed from, to run with another number.
    from: Option<String>,
    /// Borrowing it went wrong once: only its own words run it now.
    rigid: bool,
}

/// What one call adds to the job being learned.
pub(super) enum Taken {
    Moves(Vec<Move>),
    Unreplayable,
}

/// A window, as much of it as a habit needs.
pub(super) struct Seen {
    pub id: u64,
    pub pid: i32,
    pub app: String,
}

enum Tape {
    Idle,
    Learning { client: String, words: String, front: String, moves: Vec<Move> },
    /// Something in this job cannot be run again.
    Spoiled,
}

const MOVES: usize = 12;
const KEPT: usize = 200;
/// Asking again this soon after a run from memory means it did not do the job.
const AGAIN: Duration = Duration::from_secs(45);

/// Words that point at what is on screen or what was just said.
const DEICTIC: &[&str] = &[
    "this", "that", "these", "those", "it", "them", "here", "there", "last", "next", "previous", "again",
    "selected", "same", "him", "her",
];
/// Words whose meaning moves with the clock.
const TIMELY: &[&str] = &[
    "today", "tomorrow", "yesterday", "tonight", "now", "date", "time", "week", "month", "year", "latest",
    "newest", "recent", "current",
];
/// Jobs that write to someone are thought about every time.
const MESSAGES: &[&str] = &["tell", "reply", "message", "text", "email", "call", "order"];
/// With these, a different number is a different decision.
const CONSEQUENTIAL: &[&str] = &[
    "confirm", "book", "reserve", "redeem", "charge", "refund", "wire", "withdraw", "deposit", "donate", "tip",
    "bid", "dial", "print",
];
/// Follow ups, questions and reading jobs: the words alone are not the job,
/// or what matters is the answer.
const OPENERS: &[&str] = &[
    "and", "also", "then", "now", "but", "or", "so", "no", "yes", "ok", "okay", "yeah", "actually", "wait",
    "what", "what's", "whats", "who", "who's", "when", "where", "why", "how", "which", "is", "are", "am",
    "does", "did", "should", "read", "summarize", "explain", "check", "count", "find", "list", "calculate",
    "compute",
];
/// Words that ask for an action of their own, and the steps that can carry it out.
const ASKS: &[(&[&str], &[&str])] = &[
    // Keys on screen count: a calculator is typed into by clicking them.
    (&["type", "write", "enter"], &["Type", "Click"]),
    (&["click", "press", "tap", "hit", "choose", "select"], &["Click", "Shortcut"]),
];

fn plain(words: &str) -> String {
    super::normalized(words)
}

/// Words as they are filed, with "4,917" kept as one number.
fn key(words: &str) -> String {
    plain(&crate::live_view::ungrouped(words))
}

fn number(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|b| b.is_ascii_digit())
}

/// Words with every number blanked, to match a job said with another one.
fn shape(words: &str) -> String {
    words.split(' ').map(|t| if number(t) { "#" } else { t }).collect::<Vec<_>>().join(" ")
}

/// The text with one whole number swapped for another. None if it is not there.
fn renumbered(text: &str, was: &str, now: &str) -> Option<String> {
    let text = crate::live_view::ungrouped(text);
    let mut out = String::new();
    let mut found = false;
    for piece in text.split_inclusive(|c: char| !c.is_ascii_digit() && c != '.') {
        let run = piece.trim_end_matches(|c: char| !c.is_ascii_digit());
        found |= run == was;
        out.push_str(if run == was { now } else { run });
        out.push_str(&piece[run.len()..]);
    }
    found.then_some(out)
}

/// The same job for words where one number changed. The job must have typed the
/// old number and seen it afterwards, and used it nowhere else.
fn refit(habit: &Habit, said: &str) -> Option<Habit> {
    let old: Vec<&str> = habit.words.split(' ').collect();
    let new: Vec<&str> = said.split(' ').collect();
    if habit.rigid || old.len() != new.len() {
        return None;
    }
    let mut changed = old.iter().zip(&new).filter(|(a, b)| a != b);
    let (Some((&was, &now)), None) = (changed.next(), changed.next()) else { return None };
    if !number(was)
        || !number(now)
        || old.iter().filter(|t| **t == was).count() != 1
        || old.iter().any(|t| CONSEQUENTIAL.contains(t))
    {
        return None;
    }
    let proof = renumbered(habit.proof.as_deref()?, was, now)?;
    let mut moves = habit.moves.clone();
    let mut typed = false;
    for m in &mut moves {
        if let Some(expect) = m.args["expect"].as_str().and_then(|e| renumbered(e, was, now)) {
            m.args["expect"] = json!(expect);
        }
        if m.tool == "Type" && m.args["text"].as_str().is_some_and(|t| crate::live_view::ungrouped(t.trim()) == was) {
            m.args["text"] = json!(now);
            typed = true;
            continue;
        }
        let used = [
            m.anchor.as_ref().map(|a| a.name.as_str()),
            m.args["name"].as_str(),
            m.args["shortcut"].as_str(),
            m.args["text"].as_str(),
        ];
        if used.into_iter().flatten().any(|field| renumbered(field, was, was).is_some()) {
            return None;
        }
    }
    typed.then(|| Habit { words: said.into(), moves, proof: Some(proof), from: Some(habit.words.clone()), ..habit.clone() })
}

/// Whether the same words would mean the same job another day.
fn repeatable(words: &str) -> bool {
    let plain = plain(words);
    let tokens: Vec<&str> = plain.split(' ').collect();
    (2..=24).contains(&tokens.len())
        && words.len() <= 160
        && !super::dangerous(&plain)
        && !super::context_access::private_text(words)
        && !OPENERS.contains(&tokens[0])
        && !tokens
            .iter()
            // "today's" and "it's" mean what "today" and "it" mean.
            .map(|t| t.split('\'').next().unwrap_or(t))
            .any(|t| DEICTIC.contains(&t) || TIMELY.contains(&t) || MESSAGES.contains(&t))
}

/// Typed text is only replayed when it was part of what she said, with the
/// pieces of a web address allowed around it.
fn said(text: &str, words: &str) -> bool {
    let typed = plain(text);
    let typed: Vec<&str> = typed
        .split(' ')
        .filter(|t| !t.is_empty() && !["https", "http", "www", "com", "org", "net", "io"].contains(t))
        .collect();
    let words = plain(words);
    let words: Vec<&str> = words.split(' ').collect();
    !typed.is_empty() && words.windows(typed.len()).any(|run| run == typed.as_slice())
}

/// Whether the steps can be all that was asked. A run that found part of the job
/// already done leaves a step out, and running that again would claim too much.
fn covers(words: &str, moves: &[Move]) -> bool {
    let plain = plain(words);
    let tokens: Vec<&str> = plain.split(' ').collect();
    if moves.len() < 2 && tokens.iter().any(|t| matches!(*t, "and" | "then")) {
        return false;
    }
    ASKS.iter().all(|(verbs, tools)| {
        !tokens.iter().any(|t| verbs.contains(t)) || moves.iter().any(|m| tools.contains(&m.tool.as_str()))
    })
}

fn kept(args: &Value, keys: &[&str]) -> Value {
    let mut out = Map::new();
    for key in keys {
        if !args[*key].is_null() {
            out.insert((*key).into(), args[*key].clone());
        }
    }
    Value::Object(out)
}

/// One action as a move that can be run again, or None.
fn one(tool: &str, args: &Value, named: &dyn Fn(usize) -> Option<Anchor>) -> Option<Move> {
    // A replay runs on this Mac, so a step aimed at another device is never kept.
    if !args["loc"].is_null() || !args["computer"].is_null() {
        return None;
    }
    let anchor = match args["label"].as_u64() {
        Some(i) => Some(named(i as usize).filter(|a| !a.name.trim().is_empty())?),
        None if args["label"].is_null() => None,
        None => return None,
    };
    let keys: &[&str] = match tool {
        "App" if matches!(args["mode"].as_str().unwrap_or("launch"), "launch" | "switch")
            && args["name"].as_str().is_some_and(|n| !n.is_empty())
            && anchor.is_none() =>
        {
            &["mode", "name", "expect", "expect_within"]
        }
        "Shortcut"
            if anchor.is_none()
                && args["shortcut"].as_str().is_some_and(|s| {
                    let s = s.to_lowercase();
                    !s.contains("delete") && !s.contains("backspace")
                }) =>
        {
            &["shortcut", "window_handle", "background", "expect", "expect_within"]
        }
        "Type" if args["text"].is_string() => &[
            "text", "clear", "press_enter", "caret_position", "window_handle", "background", "expect",
            "expect_within",
        ],
        "Click" if anchor.is_some() => &["button", "clicks", "background", "expect", "expect_within"],
        _ => return None,
    };
    Some(Move { tool: tool.into(), args: kept(args, keys), anchor, app: None })
}

/// What a call would add to a job being learned. None for a read.
fn taken(tool: &str, args: &Value, named: &dyn Fn(usize) -> Option<Anchor>) -> Option<Taken> {
    if !super::operator::mutates(tool, args) {
        return None;
    }
    if tool != "Batch" {
        return Some(one(tool, args, named).map_or(Taken::Unreplayable, |m| Taken::Moves(vec![m])));
    }
    let Some(steps) = args["steps"].as_array() else { return Some(Taken::Unreplayable) };
    if !args["computer"].is_null() {
        return Some(Taken::Unreplayable);
    }
    let mut moves = Vec::new();
    for step in steps {
        let (tool, args) = (step["tool"].as_str().unwrap_or_default(), &step["args"]);
        if !super::operator::mutates(tool, args) {
            continue;
        }
        if !step["computer"].is_null() {
            return Some(Taken::Unreplayable);
        }
        // Control numbers change between the steps of a batch.
        match one(tool, args, &|_| None) {
            Some(m) => moves.push(m),
            None => return Some(Taken::Unreplayable),
        }
    }
    Some(Taken::Moves(moves))
}

struct Habits {
    tape: Tape,
    known: Vec<Habit>,
    /// The words last run from memory, what they borrowed, and when.
    last: Option<(String, Option<String>, Instant)>,
}

impl Habits {
    const fn new() -> Self {
        Self { tape: Tape::Idle, known: Vec::new(), last: None }
    }

    fn begin(&mut self, client: &str, words: &str, front: &str) {
        self.tape = if repeatable(words) {
            Tape::Learning { client: client.into(), words: words.into(), front: front.to_lowercase(), moves: Vec::new() }
        } else {
            Tape::Idle
        };
    }

    fn learning(&self, client: &str) -> bool {
        matches!(&self.tape, Tape::Learning { client: c, .. } if c == client)
    }

    fn keep(&mut self, client: &str, step: Taken, ok: bool) {
        if !self.learning(client) {
            return;
        }
        match (&mut self.tape, step) {
            (Tape::Learning { moves, .. }, Taken::Moves(more)) if ok && moves.len() + more.len() <= MOVES => {
                moves.extend(more)
            }
            _ => self.tape = Tape::Spoiled,
        }
    }

    /// Pilot opened the app itself before the model started. That is a step
    /// of the job too, or a run from memory would have nowhere to aim.
    fn opened(&mut self, client: &str, app: &str) {
        let open = Move { tool: "App".into(), args: json!({"mode":"launch","name":app}), anchor: None, app: None };
        self.keep(client, Taken::Moves(vec![open]), true);
    }

    fn spoil(&mut self) {
        if matches!(self.tape, Tape::Learning { .. }) {
            self.tape = Tape::Spoiled;
        }
    }

    /// The job ended. A clean one that can be aimed again is kept.
    fn close(&mut self, ok: bool, windows: &[Seen]) -> bool {
        let Tape::Learning { words, front, mut moves, .. } = std::mem::replace(&mut self.tape, Tape::Idle) else {
            return false;
        };
        if !ok || moves.is_empty() || !covers(&words, &moves) {
            return false;
        }
        let opens = moves[0].tool == "App";
        let mut opened: Option<String> = None;
        for m in &mut moves {
            if m.tool == "App" {
                opened = m.args["name"].as_str().map(str::to_lowercase);
                continue;
            }
            if m.tool == "Type" && !said(m.args["text"].as_str().unwrap_or_default(), &words) {
                return false;
            }
            let handle = m.args.as_object_mut().and_then(|a| a.remove("window_handle"));
            let app = if let Some(anchor) = &m.anchor {
                windows.iter().find(|w| w.pid == anchor.pid).map(|w| w.app.to_lowercase())
            } else if let Some(handle) = handle {
                let id = handle.as_u64().or_else(|| handle.as_str().and_then(|s| s.parse().ok()));
                windows.iter().find(|w| Some(w.id) == id).map(|w| w.app.to_lowercase())
            } else {
                opened.clone().or_else(|| (!front.is_empty()).then(|| front.clone()))
            };
            // Without an app to aim at, a key could land anywhere.
            let Some(app) = app else { return false };
            m.app = Some(app);
        }
        let words = key(&words);
        let front = (!opens).then_some(front);
        self.known.retain(|h| h.words != words || h.front != front);
        eprintln!("habit: kept a job of {} steps", moves.len());
        // Record verified transitions into the cross-run composable route graph (`AF-12`).
        {
            let mut transitions = Vec::new();
            let mut prev_sig = front
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "start".into());
            for (idx, mv) in moves.iter().enumerate() {
                let app_name = mv
                    .app
                    .clone()
                    .or_else(|| front.clone())
                    .unwrap_or_else(|| "unknown".into());
                let anchor_name = mv
                    .anchor
                    .as_ref()
                    .map(|a| a.name.clone())
                    .or_else(|| mv.args["name"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| mv.tool.clone());
                let anchor_role = mv
                    .anchor
                    .as_ref()
                    .map(|a| a.kind.clone())
                    .unwrap_or_else(|| mv.tool.clone());
                let next_sig = if idx + 1 == moves.len() {
                    words.clone()
                } else {
                    format!("after:{anchor_name}")
                };
                transitions.push(super::routes::RecordedTransition {
                    app: app_name,
                    from_sig: prev_sig.clone(),
                    to_sig: next_sig.clone(),
                    action_verb: mv.tool.clone(),
                    anchor_role,
                    anchor_name: anchor_name.clone(),
                    safety: super::routes::classify_action_safety(&mv.tool, &anchor_name),
                });
                prev_sig = next_sig;
            }
            if let Ok(mut g) = super::routes::global_routes().lock() {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                g.record_verified_run(&transitions, now_ms);
            }
        }
        self.known.push(Habit { words, front, moves, proof: None, from: None, rigid: false });
        if self.known.len() > KEPT {
            self.known.remove(0);
        }
        true
    }

    fn recall(&mut self, words: &str, front: &str, now: Instant) -> Option<Habit> {
        let words = key(words);
        if let Some((_, from, _)) =
            self.last.clone().filter(|(last, _, at)| *last == words && now.duration_since(*at) < AGAIN)
        {
            self.miss(&words, from.as_deref());
            return None;
        }
        let front = front.to_lowercase();
        let aimed = |h: &&Habit| h.front.as_ref().is_none_or(|f| *f == front);
        let habit = match self.known.iter().filter(aimed).find(|h| h.words == words) {
            Some(own) => own.clone(),
            None => self.known.iter().rev().filter(aimed).find_map(|h| refit(h, &words))?,
        };
        self.last = Some((words, habit.from.clone(), now));
        Some(habit)
    }

    /// A run that did not do the job. Those words are forgotten, and a job that
    /// was borrowed for them is not lent again.
    fn miss(&mut self, said: &str, from: Option<&str>) {
        // Immediately quarantine any composable route edges tied to a missed habit (`AF-12`).
        for h in self.known.iter().filter(|h| h.words == said) {
            if let Ok(mut g) = super::routes::global_routes().lock() {
                for mv in &h.moves {
                    if let (Some(app), Some(anchor)) = (mv.app.as_deref(), mv.anchor.as_ref()) {
                        let _ = g.quarantine_by_anchor(app, &anchor.name);
                    }
                }
            }
        }
        self.known.retain(|h| h.words != said);
        if let Some(from) = from {
            self.known.iter_mut().filter(|h| h.words == from).for_each(|h| h.rigid = true);
        }
        if self.last.as_ref().is_some_and(|(last, ..)| last == said) {
            self.last = None;
        }
    }

    /// Forgets the job that was just run from memory, if one was.
    fn forget_last(&mut self, now: Instant) -> bool {
        match self.last.take() {
            Some((words, from, at)) if now.duration_since(at) < AGAIN => {
                self.miss(&words, from.as_deref());
                true
            }
            _ => false,
        }
    }

    fn expects(&self, partial: &str) -> bool {
        let partial = key(partial);
        partial.contains(' ')
            && self.known.iter().any(|h| {
                h.words.starts_with(&partial)
                    || (h.proof.is_some() && !h.rigid && shape(&h.words).starts_with(&shape(&partial)))
            })
    }
}

static HABITS: Mutex<Habits> = Mutex::new(Habits::new());

fn habits() -> std::sync::MutexGuard<'static, Habits> {
    HABITS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// "Forget that", said right after a job ran from memory.
pub(super) fn undo_words(words: &str) -> bool {
    matches!(plain(words).as_str(), "forget that" | "forget it" | "forget that one")
}

pub(super) fn begin(client: &str, words: &str, front: &str) {
    habits().begin(client, words, front);
}

/// Before a call runs, while the controls it names are still the ones on file.
pub(super) fn take(client: &Client, tool: &str, args: &Value) -> Option<Taken> {
    if !habits().learning(&client.id) {
        return None;
    }
    taken(tool, args, &|i| {
        let labels = client.labels.read().ok()?;
        let label = labels.1.get(i)?;
        Some(Anchor { kind: label.kind.clone(), name: label.name.clone(), pid: label.el.as_ref()?.pid() })
    })
}

pub(super) fn keep(client: &str, step: Taken, ok: bool) {
    habits().keep(client, step, ok);
}

pub(super) fn opened(client: &str, app: &str) {
    habits().opened(client, app);
}

pub(super) fn spoil() {
    habits().spoil();
}

pub(super) fn close(ok: bool, proof: Option<String>) -> bool {
    if !matches!(habits().tape, Tape::Learning { .. }) {
        return false;
    }
    let windows: Vec<Seen> = super::operator::windows()
        .into_iter()
        .map(|w| Seen { id: u64::from(w.id), pid: w.pid, app: w.app })
        .collect();
    let mut habits = habits();
    let kept = habits.close(ok, &windows);
    if let Some(habit) = habits.known.last_mut().filter(|_| kept) {
        habit.proof = proof;
    }
    kept
}

pub(super) fn recall(words: &str, front: &str) -> Option<Habit> {
    habits().recall(words, front, Instant::now())
}

pub(super) fn forget(habit: &Habit) {
    habits().miss(&habit.words, habit.from.as_deref());
}

pub(super) fn forget_last() -> bool {
    habits().forget_last(Instant::now())
}

/// Whether what has been said so far is the start of a job known by heart.
pub(super) fn expects(partial: &str) -> bool {
    habits().expects(partial)
}

/// The front window of an app, waiting a moment for one that is opening.
async fn window_of(app: &str) -> Option<u32> {
    for _ in 0..20 {
        let windows = tokio::task::spawn_blocking(super::operator::windows).await.ok()?;
        if let Some(found) = windows.iter().find(|w| w.app.to_lowercase().contains(app)) {
            return Some(found.id);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    None
}

/// Runs the remembered steps, then looks for what showed last time. True when
/// that was seen. The error is how many steps were done before it went wrong.
pub(super) async fn replay(
    st: &Arc<AppState>,
    client: &Arc<Client>,
    habit: &Habit,
    events: &super::codex::Sink,
    request: u64,
) -> Result<bool, usize> {
    for (done, step) in habit.moves.iter().enumerate() {
        let missed = |why: &str| {
            eprintln!("habit: missed at step {} ({}, {why})", done + 1, step.tool);
            done
        };
        if crate::interrupt::global().is_aborted() {
            return Err(done);
        }
        let mut args = step.args.clone();
        if let Some(app) = &step.app {
            let window = window_of(app).await.ok_or_else(|| missed("its app has no window"))?;
            if let Some(anchor) = &step.anchor {
                let (ok, _) = crate::live_view::UNREPORTED
                    .scope((), super::operator::call(st, client, "Snapshot", json!({"window_handle":window})))
                    .await;
                if !ok {
                    return Err(missed("the window could not be read"));
                }
                let found: Vec<usize> = client
                    .labels
                    .read()
                    .map_err(|_| done)?
                    .1
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| l.kind == anchor.kind && l.name == anchor.name)
                    .map(|(i, _)| i)
                    .collect();
                // Two of the same name and it cannot know which one.
                let [only] = found[..] else { return Err(missed("not exactly one control of that name")) };
                args["label"] = json!(only);
            } else {
                args["window_handle"] = json!(window);
            }
        }
        super::codex::run_step(events, request, "attempt", &step.tool);
        let (ok, _) = crate::live_view::UNREPORTED
            .scope((), super::operator::call(st, client, &step.tool, args))
            .await;
        super::codex::run_step(events, request, if ok { "done" } else { "failed" }, &step.tool);
        if !ok {
            return Err(missed("the step failed"));
        }
    }
    // The same clicks are not the same result: a calculator adds digits on.
    let Some(words) = &habit.proof else { return Ok(false) };
    let app = habit.moves.iter().rev().find_map(|m| {
        m.app.clone().or_else(|| m.args["name"].as_str().map(str::to_lowercase))
    });
    let window = match app {
        Some(app) => window_of(&app).await,
        None => None,
    };
    let look = crate::live_view::expect(st, window, words, true);
    if crate::client::CURRENT.scope(client.clone(), look).await.is_err() {
        eprintln!("habit: the result was not on screen after {} steps", habit.moves.len());
        return Err(habit.moves.len());
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen() -> Vec<Seen> {
        vec![Seen { id: 7, pid: 70, app: "Calculator".into() }, Seen { id: 9, pid: 90, app: "Notes".into() }]
    }
    fn call(h: &mut Habits, tool: &str, args: Value, ok: bool) {
        let named = |i: usize| (i == 3).then(|| Anchor { kind: "button".into(), name: "Five".into(), pid: 70 });
        if let Some(step) = taken(tool, &args, &named) {
            h.keep("c", step, ok);
        }
    }

    #[test]
    fn a_clean_job_runs_again_from_the_same_words() {
        let mut h = Habits::new();
        h.begin("c", "Open calculator and press five", "Finder");
        call(&mut h, "App", json!({"mode":"launch","name":"Calculator","then_say":"Done"}), true);
        call(&mut h, "Snapshot", json!({}), true);
        call(&mut h, "Click", json!({"label":3}), true);
        assert!(h.close(true, &seen()));
        // It opens its own app, so what was in front does not matter.
        let habit = h.recall("open Calculator, and press five", "Safari", Instant::now()).unwrap();
        assert_eq!(habit.moves.len(), 2);
        assert!(habit.moves[0].args["then_say"].is_null());
        assert_eq!(habit.moves[1].app.as_deref(), Some("calculator"));
        assert_eq!(habit.moves[1].anchor.as_ref().unwrap().name, "Five");
    }

    #[test]
    fn asking_again_at_once_means_it_missed() {
        let mut h = Habits::new();
        h.begin("c", "open calculator", "Finder");
        call(&mut h, "App", json!({"name":"Calculator"}), true);
        assert!(h.close(true, &seen()));
        let now = Instant::now();
        assert!(h.recall("open calculator", "Finder", now).is_some());
        assert!(h.recall("open calculator", "Finder", now + Duration::from_secs(5)).is_none());
        assert!(h.recall("open calculator", "Finder", now + Duration::from_secs(90)).is_none(), "forgotten");
    }

    #[test]
    fn a_step_aimed_at_another_device_is_never_replayed_here() {
        let named = |_: usize| None;
        let open = json!({"mode":"launch","name":"Notes"});
        for (tool, args) in [
            ("App", json!({"mode":"launch","name":"Notes","computer":"iphone"})),
            ("Type", json!({"text":"milk","computer":"mini"})),
            ("Batch", json!({"computer":"iphone","steps":[{"tool":"App","args":open}]})),
            ("Batch", json!({"steps":[{"tool":"App","computer":"iphone","args":open}]})),
            ("Batch", json!({"steps":[{"tool":"Type","args":{"text":"milk","computer":"mini"}}]})),
        ] {
            assert!(matches!(taken(tool, &args, &named), Some(Taken::Unreplayable)), "{tool} {args}");
        }
    }

    #[test]
    fn anything_that_cannot_be_run_again_leaves_nothing() {
        for (tool, args, ok) in [
            ("Click", json!({"loc":[10,20]}), true),
            ("Click", json!({"label":4}), true),
            ("Type", json!({"text":"a long answer the model wrote"}), true),
            ("Shortcut", json!({"shortcut":"cmd+delete","window_handle":7}), true),
            ("PowerShell", json!({"command":"ls"}), true),
            ("App", json!({"name":"Calculator"}), false),
        ] {
            let mut h = Habits::new();
            h.begin("c", "open calculator and add", "Calculator");
            call(&mut h, tool, args.clone(), ok);
            assert!(!h.close(true, &seen()), "{tool} {args} {ok}");
            assert!(h.known.is_empty());
        }
        let mut h = Habits::new();
        h.begin("c", "open calculator", "Finder");
        call(&mut h, "App", json!({"name":"Calculator"}), true);
        assert!(!h.close(false, &seen()), "a job that did not work");
    }

    #[test]
    fn typed_words_must_be_hers_and_aim_at_the_app_it_was_in() {
        let mut h = Habits::new();
        h.begin("c", "open youtube in notes", "Notes");
        call(&mut h, "Type", json!({"text":"https://www.youtube.com","window_handle":9,"press_enter":true}), true);
        assert!(h.close(true, &seen()));
        assert!(h.recall("open youtube in notes", "Safari", Instant::now()).is_none(), "another app in front");
        let habit = h.recall("open youtube in notes", "notes", Instant::now()).unwrap();
        assert_eq!(habit.moves[0].app.as_deref(), Some("notes"));
        assert!(habit.moves[0].args["window_handle"].is_null());
    }

    #[test]
    fn words_that_change_meaning_are_thought_about_every_time() {
        for words in [
            "close this window", "open today's notes", "email the report to sam", "send the message",
            "what is on my screen", "and make it bigger", "calculator", "delete the old files",
        ] {
            assert!(!repeatable(words), "{words}");
        }
        for words in ["open calculator", "quit the calculator", "Open my notes and make a new one"] {
            assert!(repeatable(words), "{words}");
        }
    }

    #[test]
    fn a_run_that_left_part_out_is_not_remembered() {
        // The display already showed the number, so only the open happened.
        for words in ["open calculator and type 4821", "type 4821 in calculator", "press five in calculator"] {
            let mut h = Habits::new();
            h.begin("c", words, "Finder");
            call(&mut h, "App", json!({"name":"Calculator"}), true);
            assert!(!h.close(true, &seen()), "{words}");
        }
        for words in ["find my downloads", "calculate 7 times 8", "list my reminders"] {
            assert!(!repeatable(words), "{words}");
        }
    }

    #[test]
    fn an_app_pilot_opened_early_is_part_of_the_job() {
        let mut h = Habits::new();
        h.begin("c", "open calculator and type 7305", "Finder");
        h.opened("c", "Calculator");
        call(&mut h, "Type", json!({"text":"7305"}), true);
        assert!(h.close(true, &seen()));
        let habit = h.recall("open calculator and type 7305", "Safari", Instant::now()).unwrap();
        assert_eq!(habit.moves.iter().map(|m| m.tool.as_str()).collect::<Vec<_>>(), ["App", "Type"]);
        assert_eq!(habit.moves[1].app.as_deref(), Some("calculator"), "not whatever was in front");
    }

    #[test]
    fn typing_by_clicking_keys_is_remembered() {
        let mut h = Habits::new();
        h.begin("c", "open calculator and type 5", "Finder");
        h.opened("c", "Calculator");
        call(&mut h, "Click", json!({"label":3}), true);
        assert!(h.close(true, &seen()));
    }

    fn typed(words: &str, text: &str, proof: Option<&str>) -> Habits {
        let mut h = Habits::new();
        h.begin("c", words, "Notes");
        call(&mut h, "Type", json!({"text":text,"window_handle":9,"expect":proof}), true);
        assert!(h.close(true, &seen()), "{words}");
        h.known[0].proof = proof.map(str::to_owned);
        h
    }

    #[test]
    fn the_same_job_with_another_number_needs_no_model() {
        let mut h = typed("type 4917 in notes", "4917", Some("4,917"));
        let now = Instant::now();
        assert!(h.expects("type 58") && h.expects("type 5826 in"));
        let habit = h.recall("Type 5,826 in Notes", "Notes", now).unwrap();
        assert_eq!(habit.moves[0].args["text"], "5826");
        assert_eq!(habit.moves[0].args["expect"], "5826");
        assert_eq!(habit.proof.as_deref(), Some("5826"));
        // It did not work: the borrowed job is not lent again, its own words run.
        assert!(h.forget_last(now));
        assert!(h.recall("type 6203 in notes", "Notes", now).is_none());
        assert!(h.recall("type 4917 in notes", "Notes", now).is_some());
    }

    #[test]
    fn only_a_number_that_was_typed_and_seen_can_change() {
        for (learned, text, proof, asked) in [
            ("type 4917 in notes", "4917", None, "type 5826 in notes"),
            ("type 4917 in notes", "4917", Some("Saved"), "type 5826 in notes"),
            ("type 4917 in notes", "4917", Some("4917"), "type 5826 in stickies"),
            ("type 4917 in notes", "4917", Some("4917"), "type 5826 in notes please"),
            ("type 5 in row 5", "5", Some("5"), "type 6 in row 5"),
            ("confirm 50 in notes", "50", Some("50"), "confirm 5000 in notes"),
            ("type milk in notes", "milk", Some("milk"), "type eggs in notes"),
        ] {
            let mut h = typed(learned, text, proof);
            assert!(h.recall(asked, "Notes", Instant::now()).is_none(), "{learned} then {asked}");
        }
        assert_eq!(renumbered("total 4,917 of 14917.", "4917", "6").unwrap(), "total 6 of 14917.");
        assert!(renumbered("3.5 stars", "3", "4").is_none());
    }

    #[test]
    fn a_batch_is_learned_step_by_step() {
        let mut h = Habits::new();
        h.begin("c", "open notes and make a new one", "Finder");
        call(
            &mut h,
            "Batch",
            json!({"steps":[{"tool":"App","args":{"name":"Notes"}},{"tool":"Wait","args":{"duration":1}},
                {"tool":"Shortcut","args":{"shortcut":"cmd+n"}}]}),
            true,
        );
        assert!(h.close(true, &seen()));
        assert!(h.expects("open notes and") && !h.expects("open") && !h.expects("close notes"));
        let habit = h.recall("open notes and make a new one", "Finder", Instant::now()).unwrap();
        assert_eq!(habit.moves[1].app.as_deref(), Some("notes"));
        assert!(h.forget_last(Instant::now()));
        assert!(h.known.is_empty());
    }
}
