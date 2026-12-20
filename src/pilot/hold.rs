//! The countdown before something that is hard to take back. The owner can
//! let it run out, say go, or say anything else to keep it from happening.
use crate::interrupt::AbortFlag;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// What the owner has done since the countdown started.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Voice {
    Quiet,
    /// Words are still arriving, so the clock waits.
    Talking,
    Go,
    Stay,
}

static VOICE: LazyLock<watch::Sender<Voice>> = LazyLock::new(|| watch::channel(Voice::Quiet).0);
static COUNTING: AtomicUsize = AtomicUsize::new(0);
/// A planned hold the owner let through, which covers the action after it.
static CLEARED: Mutex<Option<Instant>> = Mutex::new(None);

/// The countdown showing is another device's, so it cannot be paused from here.
static MIRRORED: AtomicBool = AtomicBool::new(false);

/// Words that never finish must not leave it half decided.
const TALKING_LIMIT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(40);

pub(super) fn pending() -> bool {
    COUNTING.load(Ordering::SeqCst) > 0
}

/// Esc holds whatever is counting down. False when nothing was.
pub(crate) fn veto() -> bool {
    let counting = pending();
    if counting {
        VOICE.send_replace(Voice::Stay);
    }
    counting
}

/// Confirms an active countdown from an authenticated remote device (`UF-17`).
pub(crate) fn confirm_remote() -> bool {
    let counting = pending();
    if counting {
        VOICE.send_replace(Voice::Go);
    }
    counting
}

pub(super) fn cleared() {
    *CLEARED.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
}

fn already_cleared() -> bool {
    let at = CLEARED.lock().unwrap_or_else(|p| p.into_inner()).take();
    at.is_some_and(|at| at.elapsed() < Duration::from_secs(5))
}

/// Every word agrees, and at least one of them means yes.
fn agrees(text: &str) -> bool {
    const YES: &[&str] = &[
        "yes", "yeah", "yep", "sure", "go", "send", "delete", "submit", "post", "do", "confirm",
        "confirmed", "proceed",
    ];
    const ALSO: &[&str] = &["ok", "okay", "ahead", "it", "that", "now", "please"];
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '’')
        .filter(|w| !w.is_empty())
        .collect();
    !words.is_empty()
        && words.len() <= 6
        && words.iter().any(|w| YES.contains(w))
        && words.iter().all(|w| YES.contains(w) || ALSO.contains(w))
}

/// Words from the owner while a countdown is on. True means they were the
/// answer and go no further; anything else is also a new direction.
pub(super) fn hear(text: &str, finished: bool) -> bool {
    if !pending() || text.trim().is_empty() {
        return false;
    }
    // The other clock keeps running while words arrive, so the first doubt holds it.
    if MIRRORED.load(Ordering::SeqCst) {
        if !agrees(text) {
            VOICE.send_replace(Voice::Stay);
        }
        return false;
    }
    let said = if !finished {
        Voice::Talking
    } else if agrees(text) {
        Voice::Go
    } else {
        Voice::Stay
    };
    VOICE.send_replace(said);
    said == Voice::Go
}

#[derive(Debug, PartialEq)]
enum Beat {
    Wait,
    Show(u64),
    Done(bool),
}

/// One countdown. Async code and worker threads both drive this clock.
struct Clock {
    left: u64,
    tick: Duration,
    next: Instant,
    talking: Option<Instant>,
    voice: watch::Receiver<Voice>,
}

impl Clock {
    fn start(ticks: u64, tick: Duration) -> Self {
        let mut voice = VOICE.subscribe();
        VOICE.send_replace(Voice::Quiet);
        voice.mark_unchanged();
        Clock { left: ticks, tick, next: Instant::now(), talking: None, voice }
    }

    fn beat(&mut self, now: Instant) -> Beat {
        // Fresh words start the patience over.
        if self.voice.has_changed().unwrap_or(false) {
            self.talking = None;
        }
        match *self.voice.borrow_and_update() {
            Voice::Go => Beat::Done(true),
            Voice::Stay => Beat::Done(false),
            Voice::Talking => {
                if now.duration_since(*self.talking.get_or_insert(now)) > TALKING_LIMIT {
                    return Beat::Done(false);
                }
                self.next = now + self.tick;
                Beat::Wait
            }
            Voice::Quiet if now < self.next => Beat::Wait,
            Voice::Quiet if self.left == 0 => Beat::Done(true),
            Voice::Quiet => {
                let shown = self.left;
                self.left -= 1;
                self.next = now + self.tick;
                Beat::Show(shown)
            }
        }
    }
}

/// A dropped wait must not leave the owner's next words swallowed.
impl Drop for Clock {
    fn drop(&mut self) {
        COUNTING.store(0, Ordering::SeqCst);
    }
}

/// Counts `ticks` down, telling `show` what is left. True means go ahead.
/// One countdown at a time: a second job waits its turn, so "go" can only
/// mean the countdown the owner is looking at.
fn turn() -> bool {
    COUNTING.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst).is_ok()
}

pub(super) async fn count(
    ticks: u64,
    tick: Duration,
    stopped: impl Fn() -> bool,
    mut show: impl FnMut(u64),
) -> bool {
    while !turn() {
        if stopped() {
            return false;
        }
        tokio::time::sleep(POLL).await;
    }
    let mut clock = Clock::start(ticks, tick);
    loop {
        if stopped() {
            return false;
        }
        match clock.beat(Instant::now()) {
            Beat::Show(left) => show(left),
            Beat::Done(go) => return go,
            Beat::Wait => tokio::time::sleep(POLL.min(tick / 4)).await,
        }
    }
}

fn count_blocking(
    ticks: u64,
    tick: Duration,
    stopped: impl Fn() -> bool,
    mut show: impl FnMut(u64),
) -> bool {
    while !turn() {
        if stopped() {
            return false;
        }
        std::thread::sleep(POLL);
    }
    let mut clock = Clock::start(ticks, tick);
    loop {
        if stopped() {
            return false;
        }
        match clock.beat(Instant::now()) {
            Beat::Show(left) => show(left),
            Beat::Done(go) => return go,
            Beat::Wait => std::thread::sleep(POLL.min(tick / 4)),
        }
    }
}

/// A countdown the iPhone is running, drawn here too. Esc or words other than
/// agreement ask for it to be held; dropping this lets the next countdown start.
#[derive(Default)]
pub(crate) struct Mirror {
    counting: bool,
}

impl Mirror {
    /// Takes one step the phone reported. True means the owner wants it held.
    pub(crate) fn step(&mut self, phone: &Value) -> bool {
        let state = phone["state"].as_str().unwrap_or_default();
        if state == "counting" && !self.counting {
            // A countdown of this Mac's own keeps the voice until it is over.
            if !turn() {
                return false;
            }
            self.counting = true;
            VOICE.send_replace(Voice::Quiet);
            MIRRORED.store(true, Ordering::SeqCst);
        }
        super::guides::tell(json!({"phase":"hold","state":state,"left":phone["left"],"total":phone["total"],"verb":phone["verb"],"what":phone["what"]}));
        let held = self.held();
        if state != "counting" {
            self.done();
        }
        held
    }

    pub(crate) fn held(&self) -> bool {
        self.counting && *VOICE.borrow() == Voice::Stay
    }

    fn done(&mut self) {
        if std::mem::take(&mut self.counting) {
            MIRRORED.store(false, Ordering::SeqCst);
            COUNTING.store(0, Ordering::SeqCst);
        }
    }
}

impl Drop for Mirror {
    fn drop(&mut self) {
        self.done();
    }
}

/// How long the owner gets, by how hard the thing is to take back.
fn seconds(reason: &str) -> u64 {
    const GONE: &[&str] = &[
        "financial", "permanent", "empty_trash", "erase", "format", "mkfs", "dd_raw", "drop_",
        "rm_rf", "recursive", "shred", "force", "reset_hard", "clean_fd",
    ];
    if GONE.iter().any(|g| reason.contains(g)) {
        10
    } else if matches!(
        reason,
        "destructive:delete" | "shortcut:trash_delete" | "shell:kill_9" | "shell:pkill"
    ) {
        3
    } else {
        5
    }
}

/// The word shown on the timer.
fn verb(reason: &str) -> &'static str {
    let has = |words: &[&str]| words.iter().any(|w| reason.contains(w));
    if has(&["financial"]) {
        "Paying"
    } else if has(&["send", "reply", "tweet", "outbound_comms"]) {
        "Sending"
    } else if has(&["delete", "trash", "rm_", "erase", "remove", "shred"]) {
        "Deleting"
    } else if has(&["publish", "submit"]) {
        "Submitting"
    } else if has(&["shell", "eval"]) {
        "Running"
    } else {
        "Going"
    }
}

struct Risk {
    total: u64,
    verb: &'static str,
    what: String,
}

/// What a command or a file change will do, in one line. Nothing else on screen
/// shows these, so they are said beside the pointer.
pub(crate) fn unseen(name: &str, args: &Value) -> Option<String> {
    let line = match name {
        "PowerShell" => args["command"].as_str()?.lines().map(str::trim).find(|l| !l.is_empty())?.to_string(),
        "FileSystem" => {
            let mode = args["mode"].as_str()?;
            if matches!(mode, "info" | "read" | "list" | "search") {
                return None;
            }
            format!("{mode} {}", args["path"].as_str()?)
        }
        _ => return None,
    };
    Some(line.chars().take(120).collect())
}

/// `state` is `running` or `ran`.
pub(crate) fn show_unseen(line: &str, state: &str, ok: bool) {
    super::guides::tell(json!({"phase":"hold","state":state,"ok":ok,"what":line}));
}

impl Risk {
    fn new(label: &str, reason: &str) -> Self {
        let what = label.split_whitespace().collect::<Vec<_>>().join(" ");
        Risk { total: seconds(reason), verb: verb(reason), what: what.chars().take(40).collect() }
    }

    fn tell(&self, state: &str, left: u64) {
        super::guides::tell(json!({"phase":"hold","state":state,"left":left,"total":self.total,"verb":self.verb,"what":self.what}));
    }

    fn end(&self, go: bool) -> Result<(), String> {
        self.tell(if go { "released" } else { "held" }, 0);
        if go {
            Ok(())
        } else {
            Err(format!(
                "The owner held this, so nothing was done: {}. Do not retry it. Ask what they want instead.",
                if self.what.is_empty() { self.verb } else { &self.what }
            ))
        }
    }
}

/// The timer beside the pointer for one risky action.
pub(crate) async fn guard(label: &str, reason: &str, abort: &AbortFlag) -> Result<(), String> {
    if already_cleared() {
        return Ok(());
    }
    let risk = Risk::new(label, reason);
    let go = count(risk.total, Duration::from_secs(1), || abort.is_aborted(), |left| risk.tell("counting", left)).await;
    risk.end(go)
}

/// The same, for a tool that runs on a worker thread.
pub(crate) fn guard_blocking(label: &str, reason: &str, abort: &AbortFlag) -> Result<(), String> {
    if already_cleared() {
        return Ok(());
    }
    let risk = Risk::new(label, reason);
    let go = count_blocking(risk.total, Duration::from_secs(1), || abort.is_aborted(), |left| risk.tell("counting", left));
    risk.end(go)
}

#[cfg(test)]
mod tests {
    #[test]
    fn commands_and_file_changes_are_said_out_loud_and_reads_are_not() {
        let say = |name: &str, args: serde_json::Value| super::unseen(name, &args);
        assert_eq!(say("PowerShell", serde_json::json!({"command": "\n  rm -rf x\necho done"})).as_deref(), Some("rm -rf x"));
        assert_eq!(say("FileSystem", serde_json::json!({"mode": "delete", "path": "/tmp/a"})).as_deref(), Some("delete /tmp/a"));
        assert_eq!(say("FileSystem", serde_json::json!({"mode": "read", "path": "/tmp/a"})), None);
        assert_eq!(say("Click", serde_json::json!({"loc": [1, 2]})), None);
    }

    use super::*;

    #[test]
    fn a_phone_countdown_is_held_by_words_or_esc_and_then_lets_go() {
        let step = |state: &str| serde_json::json!({"state": state, "left": 3, "total": 3, "verb": "Sending", "what": "Send"});
        let mut mirror = Mirror::default();
        assert!(!mirror.step(&step("counting")) && pending());
        hear("go ahead", true);
        assert!(!mirror.held());
        hear("wai", false);
        assert!(mirror.held());
        mirror.step(&step("held"));
        assert!(!pending() && !mirror.held());
        mirror.step(&step("counting"));
        assert!(veto() && mirror.held());
        drop(mirror);
        assert!(!pending() && !veto());
    }

    #[test]
    fn only_plain_agreement_releases() {
        for yes in ["Send.", "yes, send it", "Go ahead.", "Okay, do it now", "delete it"] {
            assert!(agrees(yes), "{yes}");
        }
        for no in ["Wait.", "okay", "don't send it", "no", "send it to Sam instead", "hold on", ""] {
            assert!(!agrees(no), "{no}");
        }
    }

    #[tokio::test]
    async fn runs_out_goes_and_other_words_stay() {
        let ms = Duration::from_millis(20);
        let mut shown = Vec::new();
        assert!(count(3, ms, || false, |n| shown.push(n)).await);
        assert_eq!(shown, [3, 2, 1]);

        let waiting = tokio::spawn(count(500, ms, || false, |_| {}));
        tokio::time::sleep(ms * 3).await;
        assert!(pending());
        assert!(!hear("wait, change", false));
        assert!(!hear("wait, change the subject", true));
        assert!(!waiting.await.unwrap());

        let sending = tokio::spawn(count(500, ms, || false, |_| {}));
        tokio::time::sleep(ms * 3).await;
        assert!(hear("send it", true));
        assert!(sending.await.unwrap());
        assert!(!pending());
        assert!(!hear("send it", true), "nothing is waiting for an answer");
        assert!(!veto(), "and nothing for Esc to hold");
    }

    #[tokio::test]
    async fn a_second_job_waits_its_turn_to_count() {
        let ms = Duration::from_millis(20);
        let first = tokio::spawn(count(500, ms, || false, |_| {}));
        tokio::time::sleep(ms * 3).await;
        let second = tokio::spawn(count(500, ms, || false, |_| {}));
        tokio::time::sleep(ms * 3).await;
        // "Go" answers the countdown on screen and leaves the other to count.
        assert!(hear("send it", true));
        assert!(first.await.unwrap());
        tokio::time::sleep(ms * 6).await;
        assert!(!second.is_finished());
        assert!(!hear("no, leave it", true));
        assert!(!second.await.unwrap());
        assert!(!pending());
    }

    #[test]
    fn the_worse_the_loss_the_longer_the_wait() {
        for (reason, secs, word) in [
            ("destructive:delete", 3, "Deleting"),
            ("commit:send", 5, "Sending"),
            ("shortcut:send_message", 5, "Sending"),
            ("commit:publish", 5, "Submitting"),
            ("destructive:empty_trash", 10, "Deleting"),
            ("shell:rm_rf", 10, "Deleting"),
            ("financial:pay_now", 10, "Paying"),
            ("shell:git_push_force", 10, "Running"),
        ] {
            assert_eq!((seconds(reason), verb(reason)), (secs, word), "{reason}");
        }
    }

    #[test]
    fn a_planned_hold_covers_one_action_only() {
        cleared();
        assert!(already_cleared());
        assert!(!already_cleared());
    }
}
