//! Moves the model writes in its reply, performed as each line arrives.
//!
//! A tool call reaches Pilot only once it is completely written, so one long
//! step shows nothing for many seconds. Reply text arrives while it is being
//! written, so each finished line can be acted on while the rest is coming.

use crate::{client::Client, AppState};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};

const FENCE: &str = "```act";
/// Text this recent means the model is in the middle of writing.
const WRITING: Duration = Duration::from_secs(2);

/// What a `watch` is watching for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Until {
    Shown,
    Gone,
}

/// Branch-ahead screen guard (`when "WORDS"` / `when #ID` / `when gone "WORDS"`).
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Guard {
    Shown(String),
    Gone(String),
    Element(String),
}

#[derive(Debug, PartialEq)]
pub(super) enum Step {
    /// Which window the following moves are for.
    Window(u32),
    Open(String),
    /// Count down before the lines that follow.
    Hold(u64, String),
    /// Do not go on until these words newly show.
    Expect(String),
    /// Expect written before anything was done: the words only have to be there.
    Shown(String),
    /// Fill the owner's phone view with part of the screen.
    Zoom(Frame),
    /// Press the control showing these words, whenever it appears.
    Named(String),
    /// Debounced proactive watch backed by `chime::ChimeMachine` + `eagerness::Eagerness`.
    Watch(String, u64, Until, super::eagerness::Eagerness),
    /// Branch-ahead conditional guard: runs following lines only if guard matches, else skips to `else`/`end`.
    When(Guard),
    /// Switches the innermost `when` block to its fallback branch.
    Else,
    /// Closes the innermost `when` block.
    End,
    /// A move that may not be needed: its failing does not stop the block.
    Try(Box<Step>),
    Call(&'static str, Value),
}

#[derive(Debug, PartialEq)]
pub(super) enum Frame {
    Whole,
    /// x, y, width, height in screen points.
    Rect([i64; 4]),
    /// A numbered control, such as "#12".
    Element(String),
}

/// The owner did not let a countdown finish. Not a fault to repair.
const HELD: &str = "held";
/// Guard predicate evaluated cleanly to false -> route to `else` branch (not an error).
const GUARD_MISS: &str = "guard_miss";

#[derive(Clone, Copy, Debug)]
struct BranchFrame {
    parent_active: bool,
    matched: bool,
    in_else: bool,
}

impl BranchFrame {
    fn active(self) -> bool {
        self.parent_active && if self.in_else { !self.matched } else { self.matched }
    }
}

/// Splits streamed reply text into the finished lines of its action blocks.
#[derive(Default)]
struct Reader {
    item: String,
    partial: String,
    open: bool,
}

impl Reader {
    fn feed(&mut self, item: &str, delta: &str) -> Vec<String> {
        // A new message starts clean: a half line left by an interrupted one
        // must never be performed.
        if item != self.item {
            *self = Reader { item: item.into(), ..Default::default() };
        }
        self.partial.push_str(delta);
        let mut lines = Vec::new();
        while let Some(end) = self.partial.find('\n') {
            let line: String = self.partial.drain(..=end).collect();
            lines.extend(self.line(line.trim_end_matches(['\n', '\r'])));
        }
        lines
    }

    fn line(&mut self, line: &str) -> Option<String> {
        // Also catches a block restarted on the tail of a cut-off line.
        if line.contains(FENCE) {
            self.open = true;
        } else if line.trim_start().starts_with("```") {
            self.open = false;
        } else if self.open && !line.trim().is_empty() {
            return Some(line.trim_start().to_owned());
        }
        None
    }

    /// The turn ended well, so an unterminated last line is complete.
    fn finish(&mut self) -> Option<String> {
        let rest = std::mem::take(&mut self.partial);
        self.line(rest.trim_end())
    }
}

/// The part of a reply meant for the owner to read.
pub(super) fn prose(text: &str) -> String {
    let mut inside = false;
    let mut kept = Vec::new();
    for line in text.lines() {
        if line.contains(FENCE) {
            inside = true;
        } else if inside && line.trim_start().starts_with("```") {
            inside = false;
        } else if !inside {
            kept.push(line);
        }
    }
    kept.join("\n").trim().to_owned()
}

/// The line the owner reads when a job ends. The words after "done" are the
/// result. Text around the block is mostly the plan, which reads as not done yet.
pub(super) fn reply(text: &str, done: Option<String>, ran: usize) -> String {
    let shown = prose(text);
    // With no move behind it, words outside the block are the better answer,
    // but a "done" line that is all there is must still reach the owner: the
    // work may have run through the shell or another tool.
    if let Some(words) = done.filter(|_| ran > 0 || shown.is_empty()) {
        return words;
    }
    if shown.is_empty() && ran > 0 {
        "Done.".into()
    } else {
        shown
    }
}

fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some(other) => out.extend(['\\', other]),
            None => out.push('\\'),
        }
    }
    out
}

/// `key cmd + b` is one chord. `key tab tab` would be two presses, which one line cannot say.
fn chord(words: &[&str]) -> Result<String, &'static str> {
    let spelled = words.len() == 1 || words.iter().any(|w| w.contains('+'));
    if spelled {
        return Ok(words.join(""));
    }
    let held = |w: &&str| matches!(w.to_ascii_lowercase().as_str(), "cmd" | "command" | "ctrl" | "control" | "alt" | "option" | "shift" | "fn" | "win");
    if words[..words.len() - 1].iter().all(held) {
        return Ok(words.join("+"));
    }
    Err("write one key line per press")
}

pub(super) fn parse(line: &str) -> Result<Step, &'static str> {
    const BAD: &str = "Pilot does not know this move";
    let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
    let words: Vec<&str> = rest.split_whitespace().collect();
    let number = |i: usize| words.get(i).and_then(|w| w.parse::<f64>().ok()).map(|n| n.round() as i64).ok_or(BAD);
    let point = |i: usize| Ok::<_, &'static str>(json!([number(i)?, number(i + 1)?]));
    let mark = |shape: Value| Step::Call("Batch", json!({"action":"annotate","shapes":[shape]}));
    Ok(match verb {
        "in" => Step::Window(u32::try_from(number(0)?).map_err(|_| BAD)?),
        "open" if !rest.trim().is_empty() => Step::Open(rest.trim().to_owned()),
        "try" if !rest.is_empty() && !rest.starts_with("try ") => Step::Try(Box::new(parse(rest)?)),
        "when" if !rest.trim().is_empty() => {
            let r = rest.trim();
            if let Some(after) = r.strip_prefix("gone ") {
                let words = after.trim().trim_matches('"').trim();
                if words.is_empty() {
                    return Err(BAD);
                }
                Step::When(Guard::Gone(words.to_owned()))
            } else if r.starts_with('#') && r[1..].parse::<u64>().is_ok() {
                Step::When(Guard::Element(r.to_owned()))
            } else {
                let words = r.trim_matches('"').trim();
                if words.is_empty() {
                    return Err(BAD);
                }
                Step::When(Guard::Shown(words.to_owned()))
            }
        }
        "else" if rest.trim().is_empty() => Step::Else,
        "end" if rest.trim().is_empty() => Step::End,
        "click" if rest.len() > 2 && rest.starts_with('"') && rest.ends_with('"') => Step::Named(rest[1..rest.len() - 1].to_owned()),
        "zoom" => Step::Zoom(match words.as_slice() {
            ["off"] => Frame::Whole,
            [id] if id.strip_prefix('#').is_some_and(|i| i.parse::<u64>().is_ok()) => Frame::Element((*id).to_owned()),
            [_, _, _, _] => {
                let rect = [number(0)?, number(1)?, number(2)?, number(3)?];
                if rect[2] <= 0 || rect[3] <= 0 {
                    return Err(BAD);
                }
                Frame::Rect(rect)
            }
            _ => return Err(BAD),
        }),
        "watch" if !rest.trim().is_empty() => {
            let rest = rest.trim();
            let (until, mut rest) = rest.strip_prefix("gone ").map_or((Until::Shown, rest), |after| (Until::Gone, after.trim()));
            let mut eagerness = super::eagerness::Eagerness::Medium;
            if let Some((head, tail)) = rest.rsplit_once(' ') {
                match tail.to_ascii_lowercase().as_str() {
                    "low" => { eagerness = super::eagerness::Eagerness::Low; rest = head.trim(); }
                    "medium" => { eagerness = super::eagerness::Eagerness::Medium; rest = head.trim(); }
                    "high" => { eagerness = super::eagerness::Eagerness::High; rest = head.trim(); }
                    _ => {}
                }
            }
            let (words, seconds) = match rest.rsplit_once(' ') {
                Some((head, tail)) => tail.parse::<u64>().map_or((rest, 15), |n| (head, n)),
                None => (rest, 15),
            };
            let words = words.trim().trim_matches('"').trim();
            if words.is_empty() {
                return Err(BAD);
            }
            Step::Watch(words.to_owned(), seconds.clamp(1, 60), until, eagerness)
        }
        "expect" if !rest.trim().trim_matches('"').is_empty() => Step::Expect(rest.trim().trim_matches('"').to_owned()),
        "hold" => {
            let what = rest.split_once(' ').map_or("", |(_, what)| what.trim());
            let seconds = u64::try_from(number(0)?).map_err(|_| BAD)?.clamp(3, 15);
            Step::Hold(seconds, what.to_owned())
        }
        "click" | "dclick" | "rclick" => {
            let mut args = match words.first().and_then(|w| w.strip_prefix('#')) {
                Some(id) => json!({"label": id.parse::<u64>().map_err(|_| BAD)?}),
                None => json!({"loc": point(0)?}),
            };
            if verb == "dclick" {
                args["clicks"] = json!(2);
            }
            if verb == "rclick" {
                args["button"] = json!("right");
            }
            Step::Call("Click", args)
        }
        "pick" => {
            let (id, option) = rest.split_once(' ').ok_or(BAD)?;
            let id: u64 = id.strip_prefix('#').and_then(|i| i.parse().ok()).ok_or(BAD)?;
            if option.trim().is_empty() {
                return Err(BAD);
            }
            Step::Call("Type", json!({"label": id, "text": option.trim()}))
        }
        // A field by its id, so a whole form is one block with no tool call.
        "fill" => {
            // No text empties the field.
            let (id, text) = rest.split_once(' ').unwrap_or((rest, ""));
            let id: u64 = id.strip_prefix('#').and_then(|i| i.parse().ok()).ok_or(BAD)?;
            Step::Call("Type", json!({"label": id, "text": unescape(text), "clear": true}))
        }
        // The text is everything after the verb, spaces included.
        "type" if !rest.is_empty() => Step::Call("Type", json!({"text": unescape(rest)})),
        "key" if !words.is_empty() => Step::Call("Shortcut", json!({"shortcut": chord(&words)?})),
        "drag" => {
            if words.len() < 4 || words.len() % 2 != 0 {
                return Err(BAD);
            }
            let path = (0..words.len()).step_by(2).map(point).collect::<Result<Vec<_>, _>>()?;
            let mut args = json!({"from_loc": path[0], "loc": path[path.len() - 1], "drag": true});
            if path.len() > 2 {
                args["path"] = json!(path);
            }
            Step::Call("Move", args)
        }
        "scroll" => {
            let direction = *words.get(2).ok_or(BAD)?;
            let kind = if matches!(direction, "left" | "right") { "horizontal" } else { "vertical" };
            Step::Call("Scroll", json!({"loc": point(0)?, "direction": direction, "type": kind, "wheel_times": number(3).unwrap_or(3)}))
        }
        "draw" => {
            let mut parts = rest.splitn(3, ' ');
            let (color, width, path) = (parts.next().ok_or(BAD)?, parts.next().ok_or(BAD)?, parts.next().ok_or(BAD)?);
            let width: f64 = width.parse().map_err(|_| BAD)?;
            mark(json!({"kind":"draw","strokes":[{"d":path,"color":color,"width":width}]}))
        }
        "circle" => mark(json!({"kind":"circle","x":number(0)?,"y":number(1)?,"radius":number(2)?})),
        // Rings the element itself, so a highlight never lands beside it.
        "mark" => {
            let id: u64 = words.first().and_then(|w| w.strip_prefix('#')).and_then(|i| i.parse().ok()).ok_or(BAD)?;
            mark(json!({"kind":"rect","target_ref":format!("#{id}"),"ttl_ms":9000}))
        }
        "arrow" => mark(json!({"kind":"arrow","x":number(0)?,"y":number(1)?,"x2":number(2)?,"y2":number(3)?})),
        "label" => {
            let mut parts = rest.splitn(3, ' ');
            let (x, y, text) = (parts.next(), parts.next(), parts.next().ok_or(BAD)?);
            let at = |v: Option<&str>| v.and_then(|v| v.parse::<f64>().ok()).map(|v| v.round() as i64).ok_or(BAD);
            mark(json!({"kind":"text","x":at(x)?,"y":at(y)?,"label":text}))
        }
        "clear" => Step::Call("Batch", json!({"action":"annotate_clear"})),
        _ => return Err(BAD),
    })
}

/// A quiet action is not a broken one: a click on empty canvas changes nothing
/// that can be read, and the moves after it are still wanted.
fn only_unconfirmed(why: &str) -> bool {
    why.contains("no_effect") || why.contains("no verified effect") || why.contains("No verified effect")
}

#[derive(Default)]
struct Log {
    /// Lines performed since the model was last told.
    done: Vec<String>,
    running: Option<String>,
    /// The first line that failed. Nothing after it runs.
    failed: Option<String>,
    /// A countdown was stopped, so nothing more of this direction runs.
    held: bool,
    /// Lines that changed something, for the final check.
    changed: usize,
    /// Lines that set out to change something, seen to or not.
    tried: usize,
    ran: usize,
    /// Words it was waiting for showed up, with nothing changed since.
    proof: Option<String>,
    /// Reversible field writes performed in this request, for shadow backpatching (`AF-16`).
    ledger: super::backpatch::Ledger,
    /// Settled user request text for System-2 shadow backpatch auditing (`AF-16`).
    request_text: String,
    /// Per-step typed effect contract verdicts (`AF-21`) for fail-closed `done` gating.
    verdicts: Vec<super::effect_contract::ContractVerdict>,
    /// Outcome of the most recent explicit `expect`/`shown` guard in this block.
    explicit_expect_met: Option<bool>,
    /// Structured mid-block mistake-recovery planner (`AF-23`).
    recovery: super::recovery::MidBlockRecoveryPlanner,
    /// Latest structured recovery hint emitted for the model or halt boundary.
    recovery_note: Option<String>,
    /// Expected target application name for live `FocusHijack` detection (`AF-23`).
    expected_app: Option<String>,
}

struct Shared {
    /// Raised to discard every move not yet started.
    epoch: AtomicU64,
    log: Mutex<Log>,
    pending: watch::Sender<usize>,
    /// The request and start of its first move that changes something.
    acted: Mutex<Option<(u64, Instant)>>,
}

/// What performs one move. The app and the tests differ only here.
pub(super) type Performer = Box<
    dyn FnMut(u64, Step) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>> + Send,
>;

pub(super) type Aim = Arc<Mutex<Option<u32>>>;

/// Where the lines written in the current reply have got to.
#[derive(Debug, Default, PartialEq)]
enum Ending {
    /// No move written.
    #[default]
    Quiet,
    /// Moves written and nothing to say yet.
    Open,
    /// `done WORDS`: the request is finished and WORDS is the reply.
    Done(String),
}

pub(super) struct Moves {
    reader: Reader,
    queue: mpsc::UnboundedSender<(u64, u64, Step, String)>,
    shared: Arc<Shared>,
    wrote: Option<Instant>,
    /// The window named for the moves of this request.
    aim: Aim,
    ending: Ending,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Moves {
    fn drop(&mut self) {
        self.shared.epoch.fetch_add(1, Ordering::SeqCst);
        self.task.abort();
    }
}

impl Moves {
    pub fn new(perform: Performer, aim: Aim) -> Self {
        Self::with_app_probe(
            perform,
            aim,
            Arc::new(|| crate::mac::sys::frontmost_app_name_cg()),
        )
    }

    pub fn with_app_probe(
        mut perform: Performer,
        aim: Aim,
        app_probe: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    ) -> Self {
        let (queue, mut next) = mpsc::unbounded_channel::<(u64, u64, Step, String)>();
        let shared = Arc::new(Shared {
            epoch: AtomicU64::new(0),
            log: Mutex::new(Log::default()),
            pending: watch::channel(0).0,
            acted: Mutex::new(None),
        });
        let state = shared.clone();
        let aim_for_task = aim.clone();
        let task = tokio::spawn(async move {
            let mut branches: Vec<BranchFrame> = Vec::new();
            let mut branch_epoch = u64::MAX;
            while let Some((epoch, request, step, line)) = next.recv().await {
                if epoch != branch_epoch {
                    branches.clear();
                    branch_epoch = epoch;
                }
                let wanted = {
                    let mut log = state.log.lock().unwrap();
                    let wanted = epoch == state.epoch.load(Ordering::SeqCst)
                        && log.failed.is_none()
                        && !log.held
                        && !crate::interrupt::global().is_aborted();
                    if wanted {
                        log.running = Some(line.clone());
                    }
                    wanted
                };
                if wanted {
                    let branch_active = branches.last().map_or(true, |b| b.active());
                    match step {
                        Step::End => {
                            let mut log = state.log.lock().unwrap();
                            log.running = None;
                            if branches.pop().is_none() {
                                log.failed = Some(format!("{line}: end without matching when"));
                            }
                            state.pending.send_modify(|n| *n -= 1);
                            continue;
                        }
                        Step::Else => {
                            let mut log = state.log.lock().unwrap();
                            log.running = None;
                            match branches.last_mut() {
                                Some(top) if !top.in_else => top.in_else = true,
                                _ => log.failed = Some(format!("{line}: else without matching when")),
                            }
                            state.pending.send_modify(|n| *n -= 1);
                            continue;
                        }
                        Step::When(guard) => {
                            if !branch_active {
                                branches.push(BranchFrame { parent_active: false, matched: false, in_else: false });
                                let mut log = state.log.lock().unwrap();
                                log.running = None;
                                log.done.push(format!("{line} (branch skipped)"));
                                state.pending.send_modify(|n| *n -= 1);
                                continue;
                            }
                            let res = perform(request, Step::When(guard)).await;
                            let mut log = state.log.lock().unwrap();
                            log.running = None;
                            log.ran += 1;
                            match res {
                                Ok(()) => {
                                    branches.push(BranchFrame { parent_active: true, matched: true, in_else: false });
                                    log.done.push(format!("{line} (matched)"));
                                }
                                Err(why) if why == GUARD_MISS => {
                                    branches.push(BranchFrame { parent_active: true, matched: false, in_else: false });
                                    log.done.push(format!("{line} (missed)"));
                                }
                                Err(why) => {
                                    log.failed = Some(format!("{line}: {}", why.chars().take(300).collect::<String>()));
                                }
                            }
                            state.pending.send_modify(|n| *n -= 1);
                            continue;
                        }
                        other if !branch_active => {
                            let _ = other;
                            let mut log = state.log.lock().unwrap();
                            log.running = None;
                            log.done.push(format!("{line} (branch skipped)"));
                            state.pending.send_modify(|n| *n -= 1);
                            continue;
                        }
                        step => {
                            if super::yield_handoff::is_yielded_for_user() {
                                super::emit(json!({
                                    "phase": "goal_progress",
                                    "state": "paused",
                                    "pause_reason": super::yield_handoff::PAUSED_FOR_YOU_BANNER,
                                }));
                                let mut log = state.log.lock().unwrap();
                                log.running = None;
                                log.failed = Some(super::yield_handoff::PAUSED_FOR_YOU_BANNER.into());
                                state.pending.send_modify(|n| *n -= 1);
                                continue;
                            }
                    // Nothing has been done yet, so this can only be about what is already there.
                    let step = match step {
                        Step::Expect(text) if state.log.lock().unwrap().tried == 0 => Step::Shown(text),
                        other => other,
                    };
                    let changes = !matches!(step, Step::Window(_) | Step::Hold(..) | Step::Watch(..) | Step::Expect(_) | Step::Shown(_) | Step::Zoom(_) | Step::When(_) | Step::Else | Step::End);
                    if changes {
                        super::prewarm_cache::invalidate_on_mutation();
                        let mut acted = state.acted.lock().unwrap();
                        if acted.is_none_or(|(of, _)| of != request) {
                            *acted = Some((request, Instant::now()));
                        }
                    }
                    let (step, optional) = match step {
                        Step::Try(inner) => (*inner, true),
                        other => (other, false),
                    };
                    let opened_app = match &step {
                        Step::Open(name) => Some(name.clone()),
                        _ => None,
                    };
                    let proves = match &step {
                        Step::Expect(words) | Step::Shown(words) => Some(words.clone()),
                        _ => None,
                    };
                    if super::backpatch::is_commit_line(&line) {
                        let fixes = {
                            let mut log = state.log.lock().unwrap();
                            if log.request_text.is_empty() {
                                Vec::new()
                            } else {
                                let req_copy = log.request_text.clone();
                                log.ledger.audit_before_commit(&req_copy)
                            }
                        };
                        let mut backpatch_err: Option<String> = None;
                        for fix in fixes {
                            for patch_line in &fix.act_lines {
                                if let Ok(patch_step) = parse(patch_line) {
                                    if let Err(why) = perform(request, patch_step).await {
                                        backpatch_err = Some(format!(
                                            "shadow-backpatch #{} ({} -> {}) failed ({}); commit '{}' held",
                                            fix.label, fix.old_value, fix.new_value, why, line
                                        ));
                                        break;
                                    }
                                }
                            }
                            if backpatch_err.is_some() {
                                break;
                            }
                            super::emit(json!({
                                "phase": "goal_progress",
                                "state": "running",
                                "step_label": format!("Self-corrected #{} {} -> {}", fix.label, fix.old_value, fix.new_value),
                            }));
                            let mut log = state.log.lock().unwrap();
                            log.done.push(format!(
                                "shadow-backpatch #{}: {} -> {} ({})",
                                fix.label, fix.old_value, fix.new_value, fix.reason
                            ));
                        }
                        if let Some(err) = backpatch_err {
                            let mut log = state.log.lock().unwrap();
                            log.running = None;
                            log.failed = Some(err);
                            state.pending.send_modify(|n| *n -= 1);
                            continue;
                        }
                    }
                    let result = if matches!(step, Step::Watch(..)) {
                        let replaced = async {
                            while state.epoch.load(Ordering::SeqCst) == epoch {
                                tokio::time::sleep(Duration::from_millis(40)).await;
                            }
                        };
                        tokio::select! {
                            done = perform(request, step) => done,
                            () = replaced => Ok(()),
                        }
                    } else {
                        perform(request, step).await
                    };
                    let current_win = *aim_for_task.lock().unwrap();
                    let mut log = state.log.lock().unwrap();
                    log.running = None;
                    log.ran += 1;
                    log.tried += usize::from(changes);
                    match result {
                        Ok(()) => {
                            if let Some(app_name) = opened_app {
                                log.expected_app = Some(app_name);
                            }
                            if proves.is_some() {
                                log.explicit_expect_met = Some(true);
                            }
                            if changes || proves.is_some() {
                                log.proof = proves;
                            }
                            if let Some(v) = super::effect_contract::verdict_for_move_outcome(&line, true, false, None) {
                                log.verdicts.push(v);
                            }
                            log.changed += usize::from(changes);
                            log.ledger.record_line(current_win, &line);
                            log.done.push(line);
                        }
                        Err(why) if why == HELD => {
                            // New words already replaced the direction otherwise.
                            log.held = epoch == state.epoch.load(Ordering::SeqCst);
                            log.done.push(format!("{line} (the owner stopped it: not done)"));
                        }
                        Err(why) if only_unconfirmed(&why) => {
                            if let Some(v) = super::effect_contract::verdict_for_move_outcome(&line, false, true, Some(&why)) {
                                log.verdicts.push(v);
                            }
                            if changes {
                                let (verb, safety, hint) = super::recovery::classify_move_failure(&line, &why);
                                let (expected_app, actual_app) = if let Some(exp) = log.expected_app.clone() {
                                    let obs_front = (app_probe)().unwrap_or_else(|| exp.clone());
                                    (exp, obs_front)
                                } else {
                                    let fallback = current_win.map_or_else(|| "desktop".to_owned(), |w| format!("win-{w}"));
                                    (fallback.clone(), fallback)
                                };
                                let obs = super::recovery::StepObservation {
                                    expected_app,
                                    actual_app,
                                    modal_appeared: false,
                                    before_hash: log.ran as u64,
                                    after_hash: log.ran as u64,
                                    hint,
                                };
                                let plan = log.recovery.plan_recovery(&verb, safety, &obs);
                                log.recovery_note = Some(plan.to_hint_line());
                                if plan.halted_for_user {
                                    log.held = true;
                                    log.failed = Some(format!("{line}: committing action unconfirmed, halted for user"));
                                } else {
                                    log.done.push(format!("{line} (no change seen)"));
                                }
                            } else {
                                log.done.push(format!("{line} (no change seen)"));
                            }
                        }
                        Err(_) if optional => log.done.push(format!("{line} (not there, skipped)")),
                        Err(why) => {
                            if proves.is_some() {
                                log.explicit_expect_met = Some(false);
                            }
                            if let Some(v) = super::effect_contract::verdict_for_move_outcome(&line, false, false, Some(&why)) {
                                log.verdicts.push(v);
                            }
                            if changes {
                                let (verb, safety, hint) = super::recovery::classify_move_failure(&line, &why);
                                let (expected_app, actual_app) = if let Some(exp) = log.expected_app.clone() {
                                    let obs_front = (app_probe)().unwrap_or_else(|| exp.clone());
                                    (exp, obs_front)
                                } else {
                                    let fallback = current_win.map_or_else(|| "desktop".to_owned(), |w| format!("win-{w}"));
                                    (fallback.clone(), fallback)
                                };
                                let low_why = why.to_ascii_lowercase();
                                let obs = super::recovery::StepObservation {
                                    expected_app,
                                    actual_app,
                                    modal_appeared: low_why.contains("modal") || low_why.contains("dialog"),
                                    before_hash: log.ran as u64,
                                    after_hash: (log.ran as u64).wrapping_add(1),
                                    hint,
                                };
                                let plan = log.recovery.plan_recovery(&verb, safety, &obs);
                                if plan.halted_for_user {
                                    log.held = true;
                                }
                                log.recovery_note = Some(plan.to_hint_line());
                            }
                            // A missed expect brings the screen with it.
                            let room = if line.starts_with("expect ") { 8000 } else { 300 };
                            log.failed = Some(format!("{line}: {}", why.chars().take(room).collect::<String>()));
                        }
                    }
                        }
                    }
                }
                state.pending.send_modify(|n| *n -= 1);
            }
        });
        Self { reader: Reader::default(), queue, shared, wrote: None, aim, ending: Ending::Quiet, task }
    }

    fn push(&mut self, request: u64, line: String) {
        // "done" is the reply that ends a block, not something to perform.
        let (verb, words) = line.split_once(' ').unwrap_or((line.as_str(), ""));
        if verb == "done" {
            self.ending = Ending::Done(words.trim().to_owned());
            return;
        }
        self.ending = Ending::Open;
        match parse(&line) {
            Ok(step) => {
                self.shared.pending.send_modify(|n| *n += 1);
                let _ = self.queue.send((self.shared.epoch.load(Ordering::SeqCst), request, step, line));
            }
            Err(why) => {
                let mut log = self.shared.log.lock().unwrap();
                log.failed.get_or_insert(format!("{line}: {why}"));
            }
        }
    }

    /// More reply text. Every move completed by it starts in order.
    pub fn feed(&mut self, request: u64, item: &str, delta: &str, now: Instant) {
        self.wrote = Some(now);
        for line in self.reader.feed(item, delta) {
            self.push(request, line);
        }
    }

    /// The turn finished normally.
    pub fn finish(&mut self, request: u64) {
        if let Some(line) = self.reader.finish() {
            self.push(request, line);
        }
        self.wrote = None;
    }

    /// When the first move of this request that changes something started.
    pub fn first_act(&self, request: u64) -> Option<Instant> {
        self.shared.acted.lock().unwrap().filter(|(of, _)| *of == request).map(|(_, at)| at)
    }

    pub fn writing(&self, now: Instant) -> bool {
        self.wrote.is_some_and(|at| now.duration_since(at) < WRITING)
    }

    pub fn busy(&self) -> bool {
        *self.shared.pending.borrow() > 0
    }

    /// Ready once every queued move has run or been discarded.
    pub fn idle(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        let mut pending = self.shared.pending.subscribe();
        async move {
            let _ = pending.wait_for(|n| *n == 0).await;
        }
    }

    /// New words arrived: nothing not yet started still applies.
    pub fn cut(&mut self) {
        self.shared.epoch.fetch_add(1, Ordering::SeqCst);
        super::prewarm_cache::invalidate_on_mutation();
        self.shared.log.lock().unwrap().held = false;
        self.reader = Reader::default();
        self.wrote = None;
        self.ending = Ending::Quiet;
    }

    /// True once when a reply ran moves and ended without "done" OR its "done"
    /// was rejected by the `AF-21` dual-witness gate: the model has not verified
    /// the real screen outcome. A question is the one other way to end.
    pub fn unfinished(&mut self, reply: &str) -> bool {
        let done_rejected = matches!(self.ending, Ending::Done(_)) && {
            let log = self.shared.log.lock().unwrap();
            !log.verdicts.is_empty()
                && matches!(
                    super::effect_contract::evaluate_done_gate(&log.verdicts, log.explicit_expect_met),
                    super::effect_contract::DoneGateVerdict::DoneRejectedNeedsVerify { .. }
                )
        };
        let open = (self.ending == Ending::Open || done_rejected) && !prose(reply).trim_end().ends_with('?');
        if open {
            self.ending = Ending::Quiet;
        }
        open
    }

    /// The line the model gave with "done", gated fail-closed by `AF-21`.
    pub fn said(&self) -> Option<String> {
        // Its "done" line was written before the countdown was stopped.
        if self.held() {
            return Some("Held. I did not go ahead.".into());
        }
        let rejected = {
            let log = self.shared.log.lock().unwrap();
            !log.verdicts.is_empty()
                && matches!(
                    super::effect_contract::evaluate_done_gate(&log.verdicts, log.explicit_expect_met),
                    super::effect_contract::DoneGateVerdict::DoneRejectedNeedsVerify { .. }
                )
        };
        if rejected {
            return None;
        }
        match &self.ending {
            Ending::Done(words) if !words.is_empty() => Some(words.clone()),
            _ => None,
        }
    }

    pub fn held(&self) -> bool {
        self.shared.log.lock().unwrap().held
    }

    pub fn window(&self) -> Option<u32> {
        *self.aim.lock().unwrap()
    }

    pub fn proof(&self) -> Option<String> {
        self.shared.log.lock().unwrap().proof.clone()
    }

    pub fn failed(&self) -> bool {
        self.shared.log.lock().unwrap().failed.is_some()
    }

    /// Records the settled request text so System-2 shadow auditing (`AF-16`)
    /// can catch ASR slips (`"50"` vs `"15"`) before any commit barrier executes.
    pub fn set_request_text(&mut self, text: &str) {
        self.shared.log.lock().unwrap().request_text = text.to_owned();
    }

    /// What the model needs to know before it goes on, told once. An
    /// interrupted reply leaves no memory of the lines already performed.
    pub fn report(&mut self) -> Option<String> {
        let mut log = self.shared.log.lock().unwrap();
        let mut done = std::mem::take(&mut log.done);
        // A countdown still running has not done anything.
        done.extend(log.running.clone().filter(|line| !line.starts_with("hold ")));
        let failed = log.failed.take();
        let recovery_note = log.recovery_note.take();
        if done.is_empty() && failed.is_none() {
            return None;
        }
        // It is being shown the screen now, so a block that only checks may use what is on it.
        // Not after a miss: left-over words would pass for the result.
        if !done.iter().any(|line| line.ends_with("(no change seen)")) {
            log.tried = 0;
        }
        let mut note = String::from("Pilot's record of your action lines.");
        if !done.is_empty() {
            // The newest lines matter most when the list is long.
            let skipped = done.len().saturating_sub(40);
            note.push_str(&format!("\nAlready performed, do not repeat ({} lines", done.len()));
            note.push_str(if skipped > 0 { ", the latest 40 shown):" } else { "):" });
            for line in &done[skipped..] {
                note.push_str("\n  ");
                note.extend(line.chars().take(120));
            }
        }
        if let Some(why) = failed {
            note.push_str(&format!("\nFailed, and nothing after it ran: {why}"));
        }
        if let Some(hint) = recovery_note {
            note.push_str(&format!("\n{hint}"));
        }
        note.push_str("\nNo other line you wrote before this was performed.");
        if log.held {
            note.push_str("\nThe owner stopped the countdown. Do not do it unless they ask again.");
        }
        Some(note)
    }

    /// Ends one request: how many lines ran, and how many changed something.
    pub fn close(&mut self) -> (usize, usize) {
        let mut log = self.shared.log.lock().unwrap();
        let counts = (log.ran, log.changed);
        *log = Log::default();
        // The next request may be about another window entirely.
        *self.aim.lock().unwrap() = None;
        self.reader = Reader::default();
        self.wrote = None;
        self.ending = Ending::Quiet;
        counts
    }
}

/// Performs moves through the same tools the model calls, so stopping, the
/// pointer on screen and background work behave exactly as they do there.
pub(super) fn performer(st: Arc<AppState>, client: Arc<Client>, events: super::codex::Sink, window: Aim) -> Performer {
    Box::new(move |request, step| {
        let (st, client, events, window) = (st.clone(), client.clone(), events.clone(), window.clone());
        Box::pin(async move {
            let (tool, mut args) = match step {
                Step::Window(handle) => {
                    *window.lock().unwrap() = Some(handle);
                    return Ok(());
                }
                Step::Hold(seconds, what) => {
                    // A job she was asked about first is asked about every time.
                    super::habit::spoil();
                    let tell = |state: &str, left: u64| {
                        let _ = events.try_send((super::codex::PRIVATE, json!({"phase":"hold","request_id":request,"state":state,"left":left,"total":seconds,"what":what})));
                    };
                    let stopped = || crate::interrupt::global().is_aborted();
                    let go = super::hold::count(seconds, Duration::from_secs(1), stopped, |left| tell("counting", left)).await;
                    tell(if go { "released" } else { "held" }, 0);
                    if go {
                        super::hold::cleared();
                    }
                    return if go { Ok(()) } else { Err(HELD.into()) };
                }
                Step::Expect(ref text) | Step::Shown(ref text) => {
                    let aimed = *window.lock().unwrap();
                    let standing = matches!(step, Step::Shown(_));
                    return crate::client::CURRENT.scope(client.clone(), crate::live_view::expect(&st, aimed, text, standing)).await;
                }
                Step::Watch(ref words, seconds, until, eagerness) => {
                    let aimed = *window.lock().unwrap();
                    let poll_ms = (super::eagerness::wait_ms(eagerness, super::eagerness::PhraseKind::FastEar) / 5).clamp(60, 250);
                    let debounce_ms = match eagerness {
                        super::eagerness::Eagerness::High => 120,
                        super::eagerness::Eagerness::Medium => 250,
                        super::eagerness::Eagerness::Low => 400,
                    };
                    let mut machine = super::chime::ChimeMachine::new(super::chime::ChimeConfig {
                        debounce_ms,
                        cooldown_ms: 5_000,
                    });
                    let trigger = match until {
                        Until::Shown => super::chime::WatchTrigger::ControlAppears(words.clone()),
                        Until::Gone => super::chime::WatchTrigger::ControlDisappears(words.clone()),
                    };
                    let began = Instant::now();
                    let deadline = Duration::from_secs(seconds);
                    machine.arm(trigger, 0);
                    loop {
                        if crate::interrupt::global().is_aborted() {
                            machine.cancel();
                            return Err("stopped".into());
                        }
                        let sample = match aimed {
                            Some(win) => {
                                let found = crate::client::CURRENT
                                    .scope(client.clone(), crate::live_view::control_named(&st, Some(win), words))
                                    .await;
                                let names = match found {
                                    Some((_, restore)) => {
                                        restore();
                                        vec![words.clone()]
                                    }
                                    None => Vec::new(),
                                };
                                super::chime::WatchSample {
                                    window_title: String::new(),
                                    control_names: names,
                                    progress_word: None,
                                }
                            }
                            None => super::chime::WatchSample::default(),
                        };
                        let now_ms = began.elapsed().as_millis() as u64;
                        let step_out = machine.observe(&sample, now_ms);
                        if step_out.should_chime {
                            machine.acknowledge_chime(now_ms);
                            let _ = events.try_send((super::codex::PRIVATE, json!({
                                "phase": "watch_chime",
                                "request_id": request,
                                "target": words,
                                "until": match until { Until::Shown => "shown", Until::Gone => "gone" },
                                "detail": step_out.detail,
                            })));
                            return Ok(());
                        }
                        if began.elapsed() >= deadline {
                            machine.cancel();
                            return Err(format!("watch for {words:?} timed out after {seconds} s"));
                        }
                        tokio::time::sleep(Duration::from_millis(poll_ms)).await;
                    }
                }
                Step::Zoom(ref frame) => {
                    let rect = match frame {
                        Frame::Whole => Value::Null,
                        Frame::Rect(rect) => json!(rect),
                        Frame::Element(id) => json!(crate::agent::resolve_target_ref_rect(&st, id).ok_or("that control is not on screen now")?),
                    };
                    let _ = events.try_send((super::codex::PRIVATE, json!({"phase":"zoom","request_id":request,"rect":rect})));
                    return Ok(());
                }
                Step::Named(ref words) => {
                    let aimed = *window.lock().unwrap();
                    let found = crate::client::CURRENT.scope(client.clone(), crate::live_view::control_named(&st, aimed, words)).await;
                    let (id, restore) = found.ok_or_else(|| format!("nothing to press shows {words:?}"))?;
                    super::codex::run_step(&events, request, "attempt", "Click");
                    let (ok, items) = crate::live_view::UNREPORTED
                        .scope((), super::operator::call(&st, &client, "Click", json!({"label":id})))
                        .await;
                    restore();
                    super::codex::run_step(&events, request, if ok { "done" } else { "failed" }, "Click");
                    return if ok { Ok(()) } else { Err(items.iter().filter_map(|i| i["text"].as_str()).collect::<Vec<_>>().join(" ")) };
                }
                Step::When(ref guard) => {
                    let aimed = *window.lock().unwrap();
                    return match guard {
                        Guard::Element(id) => {
                            if crate::agent::resolve_target_ref_rect_in(&st, &client, id).is_some() {
                                Ok(())
                            } else {
                                Err(GUARD_MISS.into())
                            }
                        }
                        Guard::Shown(words) => {
                            match crate::client::CURRENT
                                .scope(client.clone(), crate::live_view::control_named(&st, aimed, words))
                                .await
                            {
                                Some((_, restore)) => {
                                    restore();
                                    Ok(())
                                }
                                None => Err(GUARD_MISS.into()),
                            }
                        }
                        Guard::Gone(words) => {
                            match crate::client::CURRENT
                                .scope(client.clone(), crate::live_view::control_named(&st, aimed, words))
                                .await
                            {
                                Some((_, restore)) => {
                                    restore();
                                    Err(GUARD_MISS.into())
                                }
                                None => Ok(()),
                            }
                        }
                    };
                }
                Step::Else | Step::End => return Ok(()),
                // Unwrapped before it gets here.
                Step::Try(_) => return Err("try wraps one move".into()),
                Step::Open(ref name) => ("App", json!({"mode":"launch","name":name})),
                Step::Call(tool, ref args) => (tool, args.clone()),
            };
            // A numbered control already belongs to a window.
            if matches!(tool, "Click" | "Type" | "Shortcut" | "Scroll" | "Move") && args["label"].is_null() {
                if let Some(handle) = *window.lock().unwrap() {
                    args["window_handle"] = json!(handle);
                }
            }
            super::codex::run_step(&events, request, "attempt", tool);
            let (ok, items) = crate::live_view::UNREPORTED
                .scope((), super::operator::call(&st, &client, tool, args.clone()))
                .await;
            super::codex::run_step(&events, request, if ok { "done" } else { "failed" }, tool);
            if !ok {
                super::operator::note_failure(&st.cfg.dir, tool, &items);
                return Err(items.iter().filter_map(|i| i["text"].as_str()).collect::<Vec<_>>().join(" "));
            }
            if let Step::Open(name) = step {
                let name = name.to_lowercase();
                let found = tokio::task::spawn_blocking(super::operator::windows).await.unwrap_or_default();
                *window.lock().unwrap() = found.iter().find(|w| w.app.to_lowercase().contains(&name)).map(|w| w.id);
            }
            Ok(())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_come_out_as_they_are_finished() {
        let mut r = Reader::default();
        assert!(r.feed("a", "Sure.\n```act\nclick 1").is_empty());
        assert_eq!(r.feed("a", "0 20\nkey cm"), ["click 10 20"]);
        assert_eq!(r.feed("a", "d+b\n```\nDone\n"), ["key cmd+b"]);
        assert!(r.finish().is_none());
    }

    #[test]
    fn an_interrupted_half_line_is_never_performed() {
        let mut r = Reader::default();
        r.feed("a", "```act\ntype half a sent");
        assert!(r.feed("b", "```act\n").is_empty());
        assert_eq!(r.feed("b", "clear\n"), ["clear"]);
        // The same, when the restarted block lands on the cut-off line.
        assert!(r.feed("b", "draw #fff 4 M1 2 C3```act\n").is_empty());
        assert_eq!(r.feed("b", "key escape\n"), ["key escape"]);
    }

    #[test]
    fn an_unclosed_block_still_runs_its_last_line_at_the_end() {
        let mut r = Reader::default();
        r.feed("a", "```act\nkey return");
        assert_eq!(r.finish().as_deref(), Some("key return"));
    }

    #[test]
    fn moves_map_onto_the_tools() {
        let said = "Display shows 9; I'll clear it first.\n```act\nclick #2\ndone Typed 7305.\n```";
        assert_eq!(reply(said, Some("Typed 7305.".into()), 1), "Typed 7305.");
        assert_eq!(reply("The total is 42.", None, 0), "The total is 42.");
        assert_eq!(reply("```act\nclick #2\n```", None, 1), "Done.");
        let answer = "```act\ndone There are 24 apps.\n```";
        assert_eq!(reply(answer, Some("There are 24 apps.".into()), 0), "There are 24 apps.");
        assert_eq!(reply("I found 24.\n```act\ndone Counted.\n```", Some("Counted.".into()), 0), "I found 24.");
        assert_eq!(parse("click 4 5"), Ok(Step::Call("Click", json!({"loc":[4,5]}))));
        assert_eq!(parse("dclick #7"), Ok(Step::Call("Click", json!({"label":7,"clicks":2}))));
        assert_eq!(parse("type a  b\\tc\\n"), Ok(Step::Call("Type", json!({"text":"a  b\tc\n"}))));
        assert_eq!(parse("fill #4 New York"), Ok(Step::Call("Type", json!({"label":4,"text":"New York","clear":true}))));
        assert!(parse("fill 4 New York").is_err() && parse("fill").is_err());
        assert_eq!(parse("key cmd + b"), Ok(Step::Call("Shortcut", json!({"shortcut":"cmd+b"}))));
        assert_eq!(parse("open Microsoft Excel"), Ok(Step::Open("Microsoft Excel".into())));
        assert_eq!(
            parse("mark #12"),
            Ok(Step::Call("Batch", json!({"action":"annotate","shapes":[{"kind":"rect","target_ref":"#12","ttl_ms":9000}]})))
        );
        assert!(parse("mark 12").is_err());
        assert_eq!(parse("expect \"Ticket filed\""), Ok(Step::Expect("Ticket filed".into())));
        assert!(parse("expect ").is_err());
        assert_eq!(parse("pick #9 New York"), Ok(Step::Call("Type", json!({"label":9,"text":"New York"}))));
        assert!(parse("pick 9 New York").is_err() && parse("pick #9 ").is_err());
        let Ok(Step::Call("Batch", args)) = parse("draw #ff0000 6 M 1 2 L 3 4") else { panic!() };
        assert_eq!(args["shapes"][0]["strokes"][0]["d"], "M 1 2 L 3 4");
        assert!(parse("click here").is_err() && parse("sing").is_err());
    }

    #[test]
    fn the_owner_reads_only_the_prose() {
        assert_eq!(prose("On it.\n```act\nclick 1 2\n```\nDone."), "On it.\nDone.");
        assert_eq!(prose("```act\nclick 1 2"), "");
        assert_eq!(prose("Code:\n```sh\nls\n```"), "Code:\n```sh\nls\n```");
    }

    fn recorder(fail_on: &'static str) -> (Moves, Arc<Mutex<Vec<String>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let out = seen.clone();
        let moves = Moves::new(Box::new(move |_, step| {
            let seen = seen.clone();
            Box::pin(async move {
                let text = format!("{step:?}");
                tokio::time::sleep(Duration::from_millis(20)).await;
                if text.contains(fail_on) {
                    return Err("broken".to_owned());
                }
                seen.lock().unwrap().push(text);
                Ok(())
            })
        }), Aim::default());
        (moves, out)
    }

    #[tokio::test]
    async fn a_reply_is_finished_by_done_or_a_question_and_never_performs_done() {
        let (mut moves, ran) = recorder("never");
        let now = Instant::now();
        moves.feed(1, "a", "```act\nclick 1 2\n```", now);
        moves.finish(1);
        moves.idle().await;
        assert!(moves.unfinished("```act\nclick 1 2\n```"));
        assert!(!moves.unfinished(""), "asked once");
        moves.feed(1, "b", "```act\nclick 3 4\ndone Opened it.\n```\n", now);
        moves.idle().await;
        assert!(!moves.unfinished(""));
        assert_eq!(moves.said().as_deref(), Some("Opened it."));
        assert_eq!(ran.lock().unwrap().len(), 2);
        moves.feed(1, "c", "```act\nclick 5 6\n```\nNow the next page.\n", now);
        moves.idle().await;
        assert!(moves.unfinished("```act\nclick 5 6\n```\nNow the next page."));
        assert_eq!(moves.said(), None);
        moves.feed(1, "d", "```act\nclick 7 8\n```\nWhich of the two?\n", now);
        moves.idle().await;
        assert!(!moves.unfinished("```act\nclick 7 8\n```\nWhich of the two?"));
    }

    #[tokio::test]
    async fn new_words_drop_what_has_not_started_and_report_what_ran() {
        let (mut moves, seen) = recorder("never");
        moves.feed(1, "a", "```act\nkey a\nkey b\nkey c\n", Instant::now());
        tokio::time::sleep(Duration::from_millis(5)).await;
        moves.cut();
        moves.idle().await;
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!(moves.first_act(1).is_some() && moves.first_act(2).is_none(), "each request keeps its own first move");
        let note = moves.report().unwrap();
        assert!(note.contains("key a") && !note.contains("key b"), "{note}");
        assert!(moves.report().is_none());
    }

    #[tokio::test]
    async fn a_failed_line_stops_the_ones_after_it() {
        let (mut moves, seen) = recorder("\"b\"");
        moves.feed(1, "a", "```act\nkey a\nkey b\nkey c\n```\n", Instant::now());
        moves.idle().await;
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!(moves.failed());
        assert!(moves.report().unwrap().contains("nothing after it ran: key b"));
        assert_eq!(moves.close(), (2, 1));
    }

    #[test]
    fn zoom_aims_the_phone_view_and_nothing_else() {
        assert_eq!(parse("key cmd shift t"), Ok(Step::Call("Shortcut", json!({"shortcut":"cmd+shift+t"}))));
        assert!(parse("key tab tab").is_err());
        assert_eq!(parse("fill #3"), Ok(Step::Call("Type", json!({"label":3,"text":"","clear":true}))));
        assert!(parse("label 10.5 20 hi").is_ok());
        assert_eq!(parse("click \"Replace\""), Ok(Step::Named("Replace".into())));
        assert_eq!(parse("try click \"Replace\""), Ok(Step::Try(Box::new(Step::Named("Replace".into())))));
        assert_eq!(parse("try").is_err() && parse("try try key cmd+b").is_err(), true);
        assert_eq!(parse("watch \"Ready\" 20"), Ok(Step::Watch("Ready".into(), 20, Until::Shown, crate::pilot::eagerness::Eagerness::Medium)));
        assert_eq!(parse("watch gone \"Spinner\" 12 high"), Ok(Step::Watch("Spinner".into(), 12, Until::Gone, crate::pilot::eagerness::Eagerness::High)));
        assert_eq!(parse("watch"), Err("Pilot does not know this move"));
        assert_eq!(parse("zoom off"), Ok(Step::Zoom(Frame::Whole)));
        assert_eq!(parse("zoom #12"), Ok(Step::Zoom(Frame::Element("#12".into()))));
        assert_eq!(parse("zoom 40 60 800 300"), Ok(Step::Zoom(Frame::Rect([40, 60, 800, 300]))));
        assert!(parse("zoom").is_err() && parse("zoom in").is_err() && parse("zoom 1 2 0 5").is_err());
    }

    #[tokio::test]
    async fn words_already_on_screen_prove_nothing_after_a_click_that_missed() {
        let ran = Arc::new(Mutex::new(Vec::new()));
        let seen = ran.clone();
        let perform: Performer = Box::new(move |_, step| {
            let seen = seen.clone();
            Box::pin(async move {
                if let Step::Call(..) = step {
                    return Err("[FAILED: no_effect] nothing moved".to_owned());
                }
                seen.lock().unwrap().push(step);
                Ok(())
            })
        });
        let mut moves = Moves::new(perform, Aim::default());
        moves.feed(1, "a", "```act\nexpect 1233\n```\n", Instant::now());
        moves.idle().await;
        moves.feed(1, "b", "```act\nclick 1 2\nexpect 1233\n```\n", Instant::now());
        moves.idle().await;
        assert_eq!(*ran.lock().unwrap(), [Step::Shown("1233".into()), Step::Expect("1233".into())]);
    }

    #[tokio::test]
    async fn words_the_model_was_shown_count_when_it_only_checks() {
        let ran = Arc::new(Mutex::new(Vec::new()));
        let seen = ran.clone();
        let perform: Performer = Box::new(move |_, step| {
            let seen = seen.clone();
            Box::pin(async move {
                seen.lock().unwrap().push(step);
                Ok(())
            })
        });
        let mut moves = Moves::new(perform, Aim::default());
        moves.feed(1, "a", "```act\nclick 1 2\n```\n", Instant::now());
        moves.idle().await;
        assert!(moves.report().is_some());
        moves.feed(1, "b", "```act\nexpect Sent\n```\n", Instant::now());
        moves.idle().await;
        assert_eq!(ran.lock().unwrap().last(), Some(&Step::Shown("Sent".into())));
    }

    #[tokio::test]
    async fn a_stopped_countdown_drops_the_rest_without_repair() {
        let ran = Arc::new(Mutex::new(Vec::new()));
        let seen = ran.clone();
        let perform: Performer = Box::new(move |_, step| {
            let seen = seen.clone();
            Box::pin(async move {
                if let Step::Hold(..) = step {
                    return Err(HELD.into());
                }
                seen.lock().unwrap().push(format!("{step:?}"));
                Ok(())
            })
        });
        let mut moves = Moves::new(perform, Aim::default());
        let reply = "```act\nhold 5 Send the email\nclick 1 2\ndone Sent.\n```\n";
        moves.feed(1, "a", reply, Instant::now());
        moves.idle().await;
        assert!(ran.lock().unwrap().is_empty());
        assert!(moves.held() && !moves.failed());
        assert_eq!(moves.said().as_deref(), Some("Held. I did not go ahead."));
        assert!(moves.report().unwrap().contains("Do not do it unless they ask again"));
        moves.cut();
        assert!(!moves.held());
    }

    #[tokio::test]
    async fn branch_ahead_when_else_end_guards_skip_inactive_irreversible_steps() {
        assert_eq!(parse("when \"Replace\""), Ok(Step::When(Guard::Shown("Replace".into()))));
        assert_eq!(parse("when gone \"Spinner\""), Ok(Step::When(Guard::Gone("Spinner".into()))));
        assert_eq!(parse("when #12"), Ok(Step::When(Guard::Element("#12".into()))));
        assert_eq!(parse("else"), Ok(Step::Else));
        assert_eq!(parse("end"), Ok(Step::End));

        // 1. Guard misses -> `then` branch (including destructive hold + click) is skipped; `else` runs.
        let ran = Arc::new(Mutex::new(Vec::new()));
        let seen = ran.clone();
        let perform: Performer = Box::new(move |_, step| {
            let seen = seen.clone();
            Box::pin(async move {
                match step {
                    Step::When(Guard::Shown(ref w)) if w == "Replace" => Err(GUARD_MISS.into()),
                    Step::When(Guard::Gone(ref w)) if w == "Spinner" => Ok(()),
                    other => {
                        seen.lock().unwrap().push(format!("{other:?}"));
                        Ok(())
                    }
                }
            })
        });
        let mut moves = Moves::new(perform, Aim::default());
        let block = "```act\nwhen \"Replace\"\nhold 10 Delete existing file\nclick \"Replace\"\nelse\nwhen gone \"Spinner\"\nclick \"Save\"\nend\nend\ndone Saved cleanly.\n```\n";
        moves.feed(1, "a", block, Instant::now());
        moves.idle().await;
        assert!(!moves.failed());
        assert_eq!(*ran.lock().unwrap(), vec!["Named(\"Save\")"]);
        assert_eq!(moves.said().as_deref(), Some("Saved cleanly."));

        // 2. Malformed stray `else` fails cleanly without running following steps.
        let ran2 = Arc::new(Mutex::new(Vec::new()));
        let seen2 = ran2.clone();
        let perform2: Performer = Box::new(move |_, step| {
            let seen2 = seen2.clone();
            Box::pin(async move {
                seen2.lock().unwrap().push(format!("{step:?}"));
                Ok(())
            })
        });
        let mut bad = Moves::new(perform2, Aim::default());
        bad.feed(1, "a", "```act\nelse\nclick 1 2\n```\n", Instant::now());
        bad.idle().await;
        assert!(bad.failed());
        assert!(ran2.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn shadow_auditor_backpatches_before_commit_barrier_executes() {
        let ran = Arc::new(Mutex::new(Vec::new()));
        let seen = ran.clone();
        let perform: Performer = Box::new(move |_, step| {
            let seen = seen.clone();
            Box::pin(async move {
                seen.lock().unwrap().push(format!("{step:?}"));
                Ok(())
            })
        });
        let aim = Arc::new(Mutex::new(Some(42u32)));
        let mut moves = Moves::new(perform, aim);
        moves.set_request_text("Order quantity 15 for sam@globex.com and submit");
        let block = "```act\nfill #7 50\nfill #8 pam@globex.com\nclick \"Send\"\n```\n";
        moves.feed(1, "a", block, Instant::now());
        moves.idle().await;
        assert!(!moves.failed());
        let steps = ran.lock().unwrap().clone();
        let expected_send = format!("{:?}", parse("click \"Send\"").unwrap());
        let expected_fix15 = format!("{:?}", parse("fill #7 15").unwrap());
        let expected_fix_sam = format!("{:?}", parse("fill #8 sam@globex.com").unwrap());
        let send_idx = steps.iter().position(|s| s == &expected_send).expect("Send ran");
        let fix15_idx = steps.iter().position(|s| s == &expected_fix15).expect("15 backpatch ran");
        let fix_sam_idx = steps.iter().position(|s| s == &expected_fix_sam).expect("email backpatch ran");
        assert!(fix15_idx < send_idx, "quantity backpatch must execute BEFORE Send: {steps:?}");
        assert!(fix_sam_idx < send_idx, "email backpatch must execute BEFORE Send: {steps:?}");
    }

    #[tokio::test]
    async fn failed_shadow_backpatch_holds_commit_barrier_so_wrong_value_never_sends() {
        let ran = Arc::new(Mutex::new(Vec::new()));
        let seen = ran.clone();
        let expected_fix15 = format!("{:?}", parse("fill #7 15").unwrap());
        let expected_fix15_for_cb = expected_fix15.clone();
        let perform: Performer = Box::new(move |_, step| {
            let seen = seen.clone();
            let fail_step = expected_fix15_for_cb.clone();
            Box::pin(async move {
                let s = format!("{step:?}");
                seen.lock().unwrap().push(s.clone());
                if s == fail_step {
                    Err("target field read-only".into())
                } else {
                    Ok(())
                }
            })
        });
        let aim = Arc::new(Mutex::new(Some(42u32)));
        let mut moves = Moves::new(perform, aim);
        moves.set_request_text("Order quantity 15 and submit");
        moves.feed(1, "a", "```act\nfill #7 50\nclick \"Send\"\n```\n", Instant::now());
        moves.idle().await;
        assert!(moves.failed(), "failed shadow backpatch must fail-closed");
        let steps = ran.lock().unwrap().clone();
        assert!(steps.iter().any(|s| s == &expected_fix15), "backpatch was attempted: {steps:?}");
        let expected_send = format!("{:?}", parse("click \"Send\"").unwrap());
        assert!(
            !steps.iter().any(|s| s == &expected_send),
            "commit line MUST NOT fire after failed shadow backpatch: {steps:?}"
        );
    }

    #[tokio::test]
    async fn af21_done_gate_rejects_unconfirmed_move_until_verified_and_blocks_contradiction() {
        let perform_unconfirmed: Performer = Box::new(move |_, step| {
            Box::pin(async move {
                match step {
                    Step::Expect(_) | Step::Shown(_) => Ok(()),
                    _ => Err("[FAILED: no_effect] no verified effect".into()),
                }
            })
        });
        let mut m1 = Moves::new(perform_unconfirmed, Arc::new(Mutex::new(Some(1u32))));
        m1.feed(1, "a", "```act\nclick #3\ndone Clicked.\n```\n", Instant::now());
        m1.idle().await;
        assert_eq!(m1.said(), None, "unconfirmed click without expect must fail-close done");
        assert!(m1.unfinished("done"), "rejected done must force screen verification");

        let perform_with_expect: Performer = Box::new(move |_, step| {
            Box::pin(async move {
                match step {
                    Step::Expect(_) | Step::Shown(_) => Ok(()),
                    _ => Err("[FAILED: no_effect] no verified effect".into()),
                }
            })
        });
        let mut m2 = Moves::new(perform_with_expect, Arc::new(Mutex::new(Some(1u32))));
        m2.feed(1, "a", "```act\nclick #3\nexpect Saved\ndone Saved cleanly.\n```\n", Instant::now());
        m2.idle().await;
        assert_eq!(m2.said().as_deref(), Some("Saved cleanly."));
        assert!(!m2.unfinished("Saved cleanly."));

        let perform_contradicted: Performer = Box::new(move |_, step| {
            Box::pin(async move {
                match step {
                    Step::Expect(_) | Step::Shown(_) => Ok(()),
                    _ => Err("ax value mismatch after type".into()),
                }
            })
        });
        let mut m3 = Moves::new(perform_contradicted, Arc::new(Mutex::new(Some(1u32))));
        m3.feed(1, "a", "```act\nfill #7 50\ndone Updated.\n```\n", Instant::now());
        m3.idle().await;
        assert_eq!(m3.said(), None, "contradicted fill must reject done");
        assert!(m3.unfinished("Updated."));
    }

    #[tokio::test]
    async fn af23_committing_failure_halts_for_user_while_reversible_failure_plans_recovery() {
        let ran = Arc::new(Mutex::new(Vec::new()));
        let seen = ran.clone();
        let perform_commit_fail: Performer = Box::new(move |_, step| {
            let seen = seen.clone();
            Box::pin(async move {
                seen.lock().unwrap().push(format!("{step:?}"));
                Err("[FAILED: no_effect] no verified effect".into())
            })
        });
        let mut m_commit = Moves::new(perform_commit_fail, Arc::new(Mutex::new(Some(7u32))));
        m_commit.feed(1, "a", "```act\nclick \"Send\"\nclick #9\n```\n", Instant::now());
        m_commit.idle().await;
        assert!(m_commit.held(), "unconfirmed committing action MUST halt for user");
        assert!(m_commit.failed(), "unconfirmed committing action must stop subsequent lines");
        assert_eq!(ran.lock().unwrap().len(), 1, "subsequent click #9 must not run after halted commit");
        let rep_commit = m_commit.report().expect("commit report");
        assert!(rep_commit.contains("IrreversibleDivergence"), "rep={rep_commit}");
        assert!(rep_commit.contains("HaltForUser"), "rep={rep_commit}");

        let perform_offscreen: Performer = Box::new(move |_, _| {
            Box::pin(async move { Err("element #5 is off-screen and not visible".into()) })
        });
        let mut m_rev = Moves::new(perform_offscreen, Arc::new(Mutex::new(Some(7u32))));
        m_rev.feed(1, "a", "```act\nclick #5\n```\n", Instant::now());
        m_rev.idle().await;
        assert!(!m_rev.held(), "reversible off-screen click must not set hard held flag");
        assert!(m_rev.failed());
        let rep_rev = m_rev.report().expect("reversible report");
        assert!(rep_rev.contains("OffScreenTarget"), "rep={rep_rev}");
        assert!(rep_rev.contains("ScrollIntoView"), "rep={rep_rev}");
    }

    #[tokio::test]
    async fn af23_real_frontmost_app_mismatch_triggers_focus_hijack_in_live_block() {
        let perform: Performer = Box::new(move |_, step| {
            Box::pin(async move {
                match step {
                    Step::Open(_) => Ok(()),
                    _ => Err("modal blocked target click".into()),
                }
            })
        });
        let probe: Arc<dyn Fn() -> Option<String> + Send + Sync> =
            Arc::new(|| Some("Slack".to_owned()));
        let mut m = Moves::with_app_probe(perform, Arc::new(Mutex::new(Some(9u32))), probe);
        m.feed(1, "a", "```act\nopen Notes\nclick #4\n```\n", Instant::now());
        m.idle().await;
        assert!(m.failed());
        assert!(!m.held());
        let rep = m.report().expect("focus hijack report");
        assert!(rep.contains("FocusHijack"), "rep={rep}");
        assert!(rep.contains("RefocusApp(\"Notes\")"), "rep={rep}");
    }
}
