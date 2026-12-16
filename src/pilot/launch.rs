//! Keep the original instruction when a named launch is just the first
//! clause. Opening an installed bundle is local. Any remaining work gets the
//! exact window and a fresh observation, never a blind keyboard event.
use super::{dangerous, normalized, resolve_app};
use crate::{control::RunState, interrupt, mac::sys, AppState};
use serde_json::json;
use std::sync::Arc;
#[derive(Debug, PartialEq, Eq, Clone)]
pub(super) struct Target(pub String);
impl Target {
    pub fn compound(text: &str) -> Option<Self> {
        let words = normalized(text);
        if dangerous(&words)
            || super::context_access::private_text(text)
            || words.split_whitespace().any(|w| {
                matches!(
                    w,
                    "not"
                        | "don't"
                        | "dont"
                        | "never"
                        | "unless"
                        | "if"
                        | "before"
                        | "maybe"
                        | "instead"
                        | "stop"
                        | "cancel"
                        | "wait"
                        | "later"
                        | "avoid"
                        | "instructions"
                )
            })
        {
            return None;
        }
        let head = super::language::request(&words);
        let rest = ["open ", "launch ", "start ", "bring up "]
            .iter()
            .find_map(|p| head.strip_prefix(p))?
            .trim_start_matches("the ");
        let i = [" and ", " then ", " to "]
            .iter()
            .filter_map(|sep| rest.find(sep))
            .min()?;
        let label = rest[..i].trim();
        if label.is_empty() || label.len() > 72 || ["and", "then", "to"].contains(&rest[i..].trim())
        {
            return None;
        }
        let app = resolve_app(label, true)?;
        if matches!(
            normalized(&app).as_str(),
            "script editor"
                | "terminal"
                | "console"
                | "iterm"
                | "shortcuts"
                | "automator"
                | "keychain access"
                | "passwords"
                | "wallet"
        ) {
            return None;
        }
        Some(Self(app))
    }
    // Speech fragments may only launch a familiar, unambiguous app. No
    // arbitrary app resolution, text entry, or completion on a partial.
    fn early(raw: &str) -> Option<Self> {
        if raw.len() > 4000 || super::context_access::private_text(raw) {
            return None;
        }
        let s = normalized(raw);
        if dangerous(&s)
            || s.split_whitespace().any(|w| {
                matches!(
                    w,
                    "not"
                        | "don't"
                        | "dont"
                        | "never"
                        | "unless"
                        | "if"
                        | "instead"
                        | "actually"
                        | "later"
                        | "maybe"
                        | "skip"
                        | "avoid"
                        | "cancel"
                        | "pause"
                        | "wait"
                        | "stop"
                        | "before"
                        | "after"
                        | "without"
                )
            })
        {
            return None;
        }
        let start = super::language::partial(&s);
        let rest = ["open ", "launch ", "start "]
            .into_iter()
            .find_map(|v| start.strip_prefix(v))?
            .trim_start_matches("the ");
        let end = [" and ", " then ", " to "]
            .iter()
            .filter_map(|delim| rest.find(delim))
            .min()
            .unwrap_or(rest.len());
        let prefix = rest[..end]
            .trim_end_matches(" and")
            .trim_end_matches(" then")
            .trim_end_matches(" to");
        let app = resolve_app(prefix, false)?;
        Some(Self(app))
    }

    async fn start(&self, st: &Arc<AppState>, id: u64) -> Result<Opened, &'static str> {
        if interrupt::global().is_aborted() || st.control.state() != RunState::Running {
            return Err("The launch was canceled.");
        }
        super::availability::require_desktop()
            .map_err(|_| "Unlock this Mac before opening a desktop app.")?;
        super::emit(json!({"phase":"navigating","detail":self.0,"id":id}));
        let response = crate::tools::call(
            st,
            "App",
            json!({"name":self.0,"mode":"launch","background":true,"pilot_exact":true}),
        )
        .await;
        if response["isError"] != false {
            return Err("I couldn’t confirm a window for the requested app on this Mac.");
        }
        let body = response["content"][0]["text"].as_str().unwrap_or_default();
        let value = |key: &str| {
            body.split_whitespace()
                .find_map(|p| p.strip_prefix(key).and_then(|s| s.parse::<u32>().ok()))
        };
        let window = value("window_handle=").ok_or("The app didn’t expose a window.")?;
        let pid = value("pid=")
            .and_then(|n| i32::try_from(n).ok())
            .ok_or("The app didn’t supply its process.")?;
        if !sys::visible_window(window).is_some_and(|w| w.pid == pid) {
            return Err("The requested window closed.");
        }
        Ok(Opened {
            window,
            pid,
            already: body.starts_with("Already open:"),
        })
    }
}

use serde_json::Value;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc::Sender, watch};
#[derive(Clone, Copy)]
struct Opened {
    window: u32,
    pid: i32,
    already: bool,
}
#[derive(Clone, Copy)]
enum Progress {
    Opening,
    Verified(Opened),
    Rejected(&'static str),
}
struct Pending {
    target: Target,
    progress: watch::Receiver<Progress>,
}
#[derive(Default)]
struct Utterance {
    id: u64,
    phone: bool,
    generation: u64,
    launched: Vec<Pending>,
}
/// Share the result, not an input macro. A completed early launch is held
/// until the user finishes speaking. A different instruction, Stop, a closed
/// window or a changed origin can never inherit a completion.
#[derive(Clone, Default)]
pub(super) struct Openings(Arc<Mutex<Utterance>>);
impl Openings {
    pub fn clear(&self) {
        if let Ok(mut v) = self.0.lock() {
            *v = Utterance::default()
        }
    }
    pub fn begin(&self, id: u64, phone: bool) {
        if let Ok(mut v) = self.0.lock() {
            let generation = interrupt::global().generation();
            if v.id != id || v.phone != phone || generation != v.generation {
                *v = Utterance {
                    id,
                    phone,
                    generation,
                    launched: Vec::new(),
                };
            }
        }
    }
    fn current(&self, id: u64) -> bool {
        id != 0
            && !interrupt::global().is_aborted()
            && self
                .0
                .lock()
                .is_ok_and(|v| v.id == id && v.generation == interrupt::global().generation())
    }
    fn watch(&self, id: u64, target: &Target) -> Option<watch::Receiver<Progress>> {
        let v = self.0.lock().ok()?;
        if v.id != id {
            return None;
        }
        v.launched
            .iter()
            .find(|r| r.target == *target)
            .map(|r| r.progress.clone())
    }
    /// Spoken "and" may be compressed into a trailing n by the recognizer
    /// when it inserts a sentence break after the app. Only resolve the
    /// destination of an existing creation request. Retain the original
    /// transcript for the provider. Never fuzzy match a new app or edit.
    pub fn spoken_destination(&self, id: u64, phone: bool, line: &str) -> Option<String> {
        if !self.current(id) {
            return None;
        }
        let target = {
            let turn = self.0.lock().ok()?;
            if turn.id != id || turn.phone != phone || turn.launched.len() != 1 {
                return None;
            }
            turn.launched.first()?.target.clone()
        };
        let clean = super::language::partial(line);
        let (verb, rest) = clean.split_once(' ')?;
        if !matches!(verb, "open" | "launch" | "start") {
            return None;
        }
        let rest = rest.trim_start_matches("the ");
        let (name, action) = rest.split_once(' ')?;
        let base = name.strip_suffix('n')?;
        if base.len() < 2
            || super::app(base)? != target.0
            || !matches!(
                action.split_whitespace().next()?,
                "make" | "create" | "draw" | "paint" | "illustrate" | "sketch" | "design" | "build"
            )
            || resolve_app(name, true).is_some()
        {
            return None;
        }
        let proposal = format!("{verb} {base} and {action}");
        (Target::early(&proposal)? == target).then_some(proposal)
    }
    pub fn prepare(&self, id: u64, raw: &str, st: Arc<AppState>) {
        if let Some(target) = Target::early(raw) {
            self.open(id, target, st)
        }
    }
    pub fn open(&self, id: u64, target: Target, st: Arc<AppState>) {
        let (tx, progress) = watch::channel(Progress::Opening);
        {
            let Ok(mut v) = self.0.lock() else { return };
            if v.id != id || v.launched.len() >= 8 || v.launched.iter().any(|r| r.target == target)
            {
                return;
            }
            v.launched.push(Pending {
                target: target.clone(),
                progress,
            });
        }
        let owner = self.clone();
        tokio::spawn(async move {
            if !owner.current(id) {
                return;
            }
            let result = tokio::select! {
                biased;
                _=tx.closed()=>return,
                _=interrupt::global().cancelled()=>return,
                result=target.start(&st,id)=>result
            };
            tx.send_replace(match result {
                Ok(opened) => Progress::Verified(opened),
                Err(why) => Progress::Rejected(why),
            });
        });
    }
    async fn verify(
        &self,
        id: u64,
        target: &Target,
        st: &Arc<AppState>,
    ) -> Result<Opened, &'static str> {
        let Some(mut rx) = self.watch(id, target) else {
            return target.start(st, id).await;
        };
        let result = tokio::time::timeout(Duration::from_secs(12), async move {
            loop {
                let state = *rx.borrow_and_update();
                match state {
                    Progress::Opening => (),
                    Progress::Verified(opened) => return Ok(opened),
                    Progress::Rejected(why) => return Err(why),
                }
                rx.changed().await.map_err(|_| "The launch was canceled.")?;
            }
        })
        .await
        .map_err(|_| "The app didn’t confirm a window in time.")??;
        if !self.current(id)
            || st.control.state() != RunState::Running
            || super::availability::require_desktop().is_err()
        {
            return Err("The launch was canceled.");
        }
        if !sys::visible_window(result.window).is_some_and(|v| v.pid == result.pid) {
            return Err("The requested window closed.");
        }
        Ok(result)
    }
    pub async fn bind(
        &self,
        id: u64,
        target: &Target,
        st: &Arc<AppState>,
    ) -> Result<(u32, i32), &'static str> {
        let result = self.verify(id, target, st).await?;
        Ok((result.window, result.pid))
    }

    pub fn settle(
        &self,
        id: u64,
        names: Vec<String>,
        st: Arc<AppState>,
        tx: Sender<(u64, Value)>,
        began: Instant,
    ) {
        let owner = self.clone();
        tokio::spawn(async move {
            let mut checked = Vec::new();
            let mut already = true;
            let mut early = false;
            let mut failure = None;
            for name in names {
                if !owner.current(id) || tx.is_closed() {
                    return;
                }
                if checked.contains(&name) {
                    continue;
                }
                let target = Target(name.clone());
                early |= owner.watch(id, &target).is_some();
                match owner.verify(id, &target, &st).await {
                    Ok(v) => {
                        already &= v.already;
                        checked.push(name)
                    }
                    Err(reason) => {
                        failure = Some(format!("{name}. {reason}"));
                        break;
                    }
                }
            }
            if !owner.current(id) || st.control.state() != RunState::Running {
                return;
            }
            let mut event = json!({"id":id,"route":"local","operation":"open","already_open":already,
                "elapsed_us":began.elapsed().as_micros(),"prepared":early});
            if let Some(why) = failure {
                event["phase"] = json!("failed");
                event["detail"] = json!(if checked.is_empty() {
                    why
                } else {
                    format!("Opened {}. {why}", checked.join(", "))
                });
            } else if !checked.is_empty() {
                event["phase"] = json!("complete");
                event["detail"] = json!(checked.join(" and "));
            } else {
                return;
            }
            let _ = tx.send((super::codex::PRIVATE, event)).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn spoken_launch_is_reversible_and_has_no_partial_document_action() {
        for line in [
            "Open Xcel",
            "Open Excel and",
            "Hey Pilot open Excel and make pixel art",
            "Please open Microsoft Excel then draw",
        ] {
            assert_eq!(
                Target::early(line),
                Some(Target("Microsoft Excel".to_owned())),
                "{line}"
            );
        }
        for line in [
            "open ex",
            "would you open pages",
            "open excel later",
            "do not open calculator",
            "open mail and send this",
            "open Terminal",
            "open passwords",
            "open excel actually wait",
        ] {
            assert_eq!(Target::early(line), None, "{line}")
        }
    }
    #[test]
    fn absorbed_joiners_require_unambiguous_earlier_speech_from_this_turn() {
        let openings = Openings::default();
        for (i, label) in ["xl", "numbers", "preview"].iter().enumerate() {
            let id = i as u64 + 4;
            openings.begin(id, true);
            let t = format!("open {label}n make an illustration");
            assert!(openings.spoken_destination(id, true, &t).is_none());
            let (_, progress) = watch::channel(Progress::Opening);
            let target = Target::early(&format!("open {label}")).unwrap();
            openings
                .0
                .lock()
                .unwrap()
                .launched
                .push(Pending { target, progress });
            assert_eq!(
                openings.spoken_destination(id, true, &t),
                Some(format!("open {label} and make an illustration"))
            );
            assert!(openings.spoken_destination(id + 1, true, &t).is_none());
            assert!(openings.spoken_destination(id, false, &t).is_none());
            for suffix in [
                "actually open Calendar",
                "make it later",
                "send a message",
                "write into the last file",
                "make a drawing instead",
                "make a drawing then delete the file",
            ] {
                assert!(openings
                    .spoken_destination(id, true, &normalized(&format!("open {label}n {suffix}")))
                    .is_none());
            }
        }
        assert!(openings
            .spoken_destination(6, true, "open xln make art")
            .is_none());
    }
    #[test]
    fn completed_receipt_is_scoped_to_one_app_source_and_utterance() {
        let launches = Openings::default();
        launches.begin(44, true);
        let target = Target("Calculator".to_owned());
        let (tx, progress) = watch::channel(Progress::Opening);
        launches.0.lock().unwrap().launched.push(Pending {
            target: target.clone(),
            progress,
        });
        tx.send_replace(Progress::Verified(Opened {
            window: 7,
            pid: 4,
            already: true,
        }));
        launches.begin(44, true);
        assert!(matches!(
            *launches.watch(44, &target).unwrap().borrow(),
            Progress::Verified(_)
        ));
        assert!(launches.watch(44, &Target("Notes".to_owned())).is_none());
        assert!(launches.watch(45, &target).is_none());
        launches.begin(44, false);
        assert!(launches.watch(44, &target).is_none());
        assert!(tx.is_closed())
    }
    #[test]
    fn first_step_owns_its_window() {
        for line in [
            "Open Calculator and compare these totals",
            "Can you open the calculator then use its keys",
            "please launch Calculator to work out a split",
        ] {
            assert_eq!(
                Target::compound(line),
                Some(Target("Calculator".to_owned()))
            )
        }
        for line in [
            "Open Calculator",
            "How do I open Excel and save?",
            "Don't open Calculator and use it",
            "Open Calendar and send a note",
            "Open Calculator then wait",
            "Open Excel and then instead open Preview",
        ] {
            assert_eq!(Target::compound(line), None)
        }
    }
}
