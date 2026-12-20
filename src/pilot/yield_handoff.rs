//! Co-Pilot Yield-to-Reanchor Handoff (`UF-03`: "Keep Going From Where I Left Off").
//!
//! Bridges `crate::interrupt::SYNTHETIC_EVENT_TAG (0x574D_4350)` passive HID
//! filtering with a micro-bump guard (`12 px`), instant physical-human yield,
//! and a compact `<= 180`-char `[User changed while paused: ...]` summary
//! injected seamlessly on resume (`0` screenshots, ~30 tokens).

#![forbid(unsafe_code)]

use crate::interrupt::{TakeoverState, SYNTHETIC_EVENT_TAG, TAKEOVER_MOVE_THRESHOLD_PX};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HidEventKind {
    MouseMove { x: i32, y: i32 },
    MouseClick { x: i32, y: i32 },
    KeyDown { keycode: u16 },
    Scroll { dy: i32 },
}

#[derive(Clone, Debug)]
pub struct HidEvent {
    pub user_data_tag: i64,
    pub kind: HidEventKind,
    pub front_app: String,
    pub ts_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldState {
    pub label: String,
    pub value: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UiDigest {
    pub app: String,
    pub window_title: String,
    pub fields: Vec<FieldState>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum YieldState {
    Active,
    Yielded {
        since_ms: u64,
        reason: &'static str,
        pre_yield: UiDigest,
    },
    AwaitingResumeConfirm {
        reason: &'static str,
        delta_summary: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffAction {
    Continue,
    PauseForUser { reason: &'static str },
    HoldYielded,
    ResumeClean,
    ResumeWithUserDelta(String),
}

pub const PAUSED_FOR_YOU_BANNER: &str = "Paused for you - say 'resume'";

pub struct YieldReanchorBridge {
    state: YieldState,
    bump_px: f64,
    idle_resume_ms: u64,
    last_human_ms: u64,
    anchor_pt: Option<(i32, i32)>,
    human_mutated: bool,
    pending_resume_delta: Option<String>,
}

impl YieldReanchorBridge {
    pub fn new(bump_px: f64, idle_resume_ms: u64) -> Self {
        Self {
            state: YieldState::Active,
            bump_px,
            idle_resume_ms,
            last_human_ms: 0,
            anchor_pt: None,
            human_mutated: false,
            pending_resume_delta: None,
        }
    }

    pub fn state(&self) -> &YieldState {
        &self.state
    }

    pub fn is_yielded(&self) -> bool {
        !matches!(self.state, YieldState::Active)
    }

    pub fn pause_banner(&self) -> Option<String> {
        match &self.state {
            YieldState::Active => None,
            YieldState::Yielded { reason, .. } | YieldState::AwaitingResumeConfirm { reason, .. } => {
                Some(format!("{PAUSED_FOR_YOU_BANNER} ({reason})"))
            }
        }
    }

    /// Processes a passive `CGEventTap` HID event tagged with `SYNTHETIC_EVENT_TAG`.
    pub fn on_hid(&mut self, ev: &HidEvent, current_ui: &UiDigest) -> HandoffAction {
        if ev.user_data_tag == SYNTHETIC_EVENT_TAG {
            return match self.state {
                YieldState::Active => HandoffAction::Continue,
                YieldState::Yielded { .. } | YieldState::AwaitingResumeConfirm { .. } => {
                    HandoffAction::HoldYielded
                }
            };
        }

        let trigger: Option<&'static str> = match ev.kind {
            HidEventKind::MouseClick { .. } => {
                self.human_mutated = true;
                Some("you clicked")
            }
            HidEventKind::KeyDown { .. } => {
                self.human_mutated = true;
                Some("you typed")
            }
            HidEventKind::Scroll { dy } if dy.abs() >= 2 => {
                self.human_mutated = true;
                Some("you scrolled")
            }
            HidEventKind::MouseMove { x, y } => match self.anchor_pt {
                None => {
                    self.anchor_pt = Some((x, y));
                    None
                }
                Some((ax, ay)) => {
                    let dist = ((x - ax) as f64).hypot((y - ay) as f64);
                    if dist >= self.bump_px {
                        self.anchor_pt = Some((x, y));
                        Some("you moved the pointer")
                    } else {
                        None
                    }
                }
            },
            HidEventKind::Scroll { .. } => None,
        };

        if let Some(reason) = trigger {
            self.last_human_ms = ev.ts_ms;
            if matches!(self.state, YieldState::Active) {
                self.state = YieldState::Yielded {
                    since_ms: ev.ts_ms,
                    reason,
                    pre_yield: current_ui.clone(),
                };
                return HandoffAction::PauseForUser { reason };
            }
            return HandoffAction::HoldYielded;
        }
        match self.state {
            YieldState::Active => HandoffAction::Continue,
            _ => HandoffAction::HoldYielded,
        }
    }

    /// Syncs an external `crate::interrupt::TakeoverState::UserTakeover` transition.
    pub fn sync_takeover(&mut self, ts_ms: u64, current_ui: &UiDigest) -> bool {
        if matches!(self.state, YieldState::Active) {
            self.last_human_ms = ts_ms;
            self.state = YieldState::Yielded {
                since_ms: ts_ms,
                reason: "you took control",
                pre_yield: current_ui.clone(),
            };
            true
        } else {
            false
        }
    }

    /// Owner says "ok resume" / "keep going" or clicks Resume.
    pub fn explicit_resume(&mut self, post_yield: &UiDigest) -> HandoffAction {
        let pre = match &self.state {
            YieldState::Yielded { pre_yield, .. } => pre_yield.clone(),
            YieldState::AwaitingResumeConfirm { delta_summary, .. } => {
                let msg = delta_summary.clone();
                self.reset_active();
                self.pending_resume_delta = Some(msg.clone());
                return HandoffAction::ResumeWithUserDelta(msg);
            }
            YieldState::Active => return HandoffAction::Continue,
        };
        let delta = summarize_user_delta(&pre, post_yield);
        self.reset_active();
        if let Some(summary) = delta {
            self.pending_resume_delta = Some(summary.clone());
            HandoffAction::ResumeWithUserDelta(summary)
        } else {
            HandoffAction::ResumeClean
        }
    }

    /// Periodic idle tick: auto-resumes with delta after `idle_resume_ms`.
    pub fn tick(&mut self, now_ms: u64, post_yield: &UiDigest) -> HandoffAction {
        let pre = match &self.state {
            YieldState::Yielded { pre_yield, .. } => pre_yield.clone(),
            YieldState::Active => return HandoffAction::Continue,
            YieldState::AwaitingResumeConfirm { .. } => return HandoffAction::HoldYielded,
        };
        if self.idle_resume_ms == 0 || now_ms.saturating_sub(self.last_human_ms) < self.idle_resume_ms {
            return HandoffAction::HoldYielded;
        }
        let delta = summarize_user_delta(&pre, post_yield);
        self.reset_active();
        match delta {
            Some(summary) => {
                self.pending_resume_delta = Some(summary.clone());
                HandoffAction::ResumeWithUserDelta(summary)
            }
            None => HandoffAction::ResumeClean,
        }
    }

    pub fn take_pending_delta(&mut self) -> Option<String> {
        self.pending_resume_delta.take()
    }

    fn reset_active(&mut self) {
        self.state = YieldState::Active;
        self.anchor_pt = None;
        self.human_mutated = false;
    }
}

/// Computes a compact `<= 180`-char natural-language delta between pre-yield and post-yield UI state.
pub fn summarize_user_delta(pre: &UiDigest, post: &UiDigest) -> Option<String> {
    let mut parts = Vec::new();
    if !post.app.is_empty() && pre.app != post.app {
        parts.push(format!("switched app {} -> {}", pre.app, post.app));
    } else if !post.window_title.is_empty() && pre.window_title != post.window_title {
        parts.push(format!("switched window to '{}'", post.window_title));
    }
    for pf in &post.fields {
        match pre.fields.iter().find(|f| f.label == pf.label) {
            Some(old) if old.value != pf.value => {
                parts.push(format!("{} '{}' -> '{}'", pf.label, old.value, pf.value));
            }
            None if !pf.value.is_empty() => {
                parts.push(format!("{} = '{}'", pf.label, pf.value));
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        return None;
    }
    let mut out = format!("[User changed while paused: {}]", parts.join("; "));
    if out.len() > 180 {
        let mut end = 176.min(out.len());
        while end > 0 && !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
        out.push_str("...]");
    }
    Some(out)
}

/// Recognizes natural spoken resume-from-handoff phrases.
pub fn is_resume_phrase(utterance: &str) -> bool {
    let low = utterance.trim().to_ascii_lowercase();
    matches!(
        low.as_str(),
        "ok resume"
            | "okay resume"
            | "resume"
            | "keep going"
            | "continue"
            | "keep going from where i left off"
            | "take back over"
            | "your turn"
    )
}

pub fn global() -> &'static Mutex<YieldReanchorBridge> {
    static BRIDGE: OnceLock<Mutex<YieldReanchorBridge>> = OnceLock::new();
    BRIDGE.get_or_init(|| {
        Mutex::new(YieldReanchorBridge::new(
            TAKEOVER_MOVE_THRESHOLD_PX,
            crate::interrupt::DEFAULT_TAKEOVER_IDLE_RESUME_MS,
        ))
    })
}

/// Best-effort capture of the frontmost app, window title, and focused field value
/// for real `[User changed while paused: ...]` diffs. Never call this synchronously
/// from the real-time `CGEventTap` callback thread; dispatch off-tap via
/// `dispatch_live_tap_hid`.
pub fn capture_live_ui_digest() -> UiDigest {
    #[cfg(target_os = "macos")]
    {
        if !crate::mac::ax::trusted() {
            return UiDigest::default();
        }
        let sys = crate::mac::ax::El::system();
        let Some(app_el) = sys.el_attr("AXFocusedApplication") else {
            return UiDigest::default();
        };
        let app = app_el.str_attr("AXTitle").unwrap_or_default();
        let window_title = app_el
            .el_attr("AXFocusedWindow")
            .and_then(|w| w.str_attr("AXTitle"))
            .unwrap_or_default();
        let mut fields = Vec::new();
        if let Some(focused) = app_el.el_attr("AXFocusedUIElement") {
            let label = focused
                .str_attr("AXTitle")
                .filter(|s| !s.trim().is_empty())
                .or_else(|| focused.str_attr("AXDescription").filter(|s| !s.trim().is_empty()))
                .or_else(|| focused.str_attr("AXPlaceholderValue").filter(|s| !s.trim().is_empty()))
                .unwrap_or_else(|| focused.role());
            if let Some(val) = focused.str_attr("AXValue") {
                let compact: String = val.trim().chars().take(80).collect();
                if !label.trim().is_empty() && !compact.is_empty() {
                    fields.push(FieldState { label, value: compact });
                }
            }
        }
        UiDigest {
            app,
            window_title,
            fields,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        UiDigest::default()
    }
}

/// Non-blocking off-tap queue invoked from `src/interrupt.rs` passive `CGEventTap`.
/// Synthetic events (`SYNTHETIC_EVENT_TAG`) return immediately in nanoseconds with
/// zero locks; real human HID events are forwarded to a bounded background worker
/// that safely captures `capture_live_ui_digest()` and updates `YieldReanchorBridge`.
pub fn dispatch_live_tap_hid(user_data_tag: i64, kind: HidEventKind, ts_ms: u64) {
    if user_data_tag == SYNTHETIC_EVENT_TAG {
        return;
    }
    static TX: OnceLock<std::sync::mpsc::SyncSender<(i64, HidEventKind, u64)>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(i64, HidEventKind, u64)>(32);
        let _ = std::thread::Builder::new()
            .name("pilot-yield-hid".into())
            .spawn(move || {
                while let Ok((tag, k, ts)) = rx.recv() {
                    let already_yielded = global().lock().is_ok_and(|b| b.is_yielded());
                    let ui = if already_yielded {
                        UiDigest::default()
                    } else {
                        capture_live_ui_digest()
                    };
                    let ev = HidEvent {
                        user_data_tag: tag,
                        kind: k,
                        front_app: ui.app.clone(),
                        ts_ms: ts,
                    };
                    if let Ok(mut b) = global().lock() {
                        let _ = b.on_hid(&ev, &ui);
                    }
                }
            });
        tx
    });
    let _ = tx.try_send((user_data_tag, kind, ts_ms));
}

/// Returns true if either the global interrupt guard is in `UserTakeover` or
/// `YieldReanchorBridge` is currently yielded for the user.
pub fn is_yielded_for_user() -> bool {
    if crate::interrupt::global().takeover_state() == TakeoverState::UserTakeover {
        let already = global().lock().is_ok_and(|b| b.is_yielded());
        if !already {
            let ui = capture_live_ui_digest();
            if let Ok(mut b) = global().lock() {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                b.sync_takeover(now, &ui);
            }
        }
        return true;
    }
    global().lock().is_ok_and(|b| b.is_yielded())
}

/// Resumes from a co-pilot yield using the latest `UiDigest`, returning any
/// compact `<= 180`-char `[User changed while paused: ...]` summary.
pub fn resume_with_digest(post_yield: &UiDigest) -> Option<String> {
    let mut delta = None;
    if let Ok(mut b) = global().lock() {
        if let HandoffAction::ResumeWithUserDelta(msg) = b.explicit_resume(post_yield) {
            delta = Some(msg);
        }
    }
    delta
}

/// Drains any pending `[User changed while paused: ...]` context note to prepend
/// to the next provider turn (`codex.rs::Link::enqueue`).
pub fn take_pending_resume_delta() -> Option<String> {
    global().lock().ok().and_then(|mut b| b.take_pending_delta())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ui(qty: &str, app: &str) -> UiDigest {
        UiDigest {
            app: app.into(),
            window_title: "Order Form".into(),
            fields: vec![
                FieldState { label: "Quantity".into(), value: qty.into() },
                FieldState { label: "Email".into(), value: "owner@example.com".into() },
            ],
        }
    }

    #[test]
    fn zero_false_yields_on_1000_synthetic_events_and_micro_bumps() {
        let mut bridge = YieldReanchorBridge::new(12.0, 5_000);
        let ui = sample_ui("10", "Safari");

        for i in 0..1_000u64 {
            let ev = HidEvent {
                user_data_tag: SYNTHETIC_EVENT_TAG,
                kind: if i % 3 == 0 {
                    HidEventKind::MouseClick { x: 400 + (i % 50) as i32, y: 300 }
                } else {
                    HidEventKind::MouseMove { x: 100 + i as i32, y: 200 }
                },
                front_app: "Safari".into(),
                ts_ms: i * 8,
            };
            assert_eq!(bridge.on_hid(&ev, &ui), HandoffAction::Continue);
        }

        let m1 = HidEvent { user_data_tag: 0, kind: HidEventKind::MouseMove { x: 500, y: 500 }, front_app: "Safari".into(), ts_ms: 9_000 };
        let m2 = HidEvent { user_data_tag: 0, kind: HidEventKind::MouseMove { x: 506, y: 502 }, front_app: "Safari".into(), ts_ms: 9_020 };
        assert_eq!(bridge.on_hid(&m1, &ui), HandoffAction::Continue);
        assert_eq!(bridge.on_hid(&m2, &ui), HandoffAction::Continue);
        assert!(!bridge.is_yielded());
    }

    #[test]
    fn instant_human_yield_and_compact_delta_on_resume() {
        let mut bridge = YieldReanchorBridge::new(12.0, 5_000);
        let pre = sample_ui("15", "Safari");

        let click = HidEvent {
            user_data_tag: 0,
            kind: HidEventKind::MouseClick { x: 240, y: 310 },
            front_app: "Safari".into(),
            ts_ms: 1_000,
        };
        assert_eq!(
            bridge.on_hid(&click, &pre),
            HandoffAction::PauseForUser { reason: "you clicked" }
        );
        assert!(bridge.pause_banner().unwrap().starts_with(PAUSED_FOR_YOU_BANNER));

        let synth = HidEvent {
            user_data_tag: SYNTHETIC_EVENT_TAG,
            kind: HidEventKind::KeyDown { keycode: 36 },
            front_app: "Safari".into(),
            ts_ms: 1_050,
        };
        assert_eq!(bridge.on_hid(&synth, &pre), HandoffAction::HoldYielded);

        let post = sample_ui("22", "Safari");
        match bridge.explicit_resume(&post) {
            HandoffAction::ResumeWithUserDelta(msg) => {
                assert!(msg.contains("Quantity '15' -> '22'"), "got {msg}");
                assert!(msg.len() <= 180);
            }
            other => panic!("expected ResumeWithUserDelta, got {other:?}"),
        }
        assert!(bridge.take_pending_delta().unwrap().contains("Quantity '15' -> '22'"));
        assert_eq!(*bridge.state(), YieldState::Active);
    }

    #[test]
    fn idle_auto_resume_and_180_char_cap_and_resume_phrases() {
        assert!(is_resume_phrase("ok resume"));
        assert!(is_resume_phrase("Keep going from where I left off"));
        assert!(!is_resume_phrase("open Safari"));

        let mut bridge = YieldReanchorBridge::new(12.0, 5_000);
        let pre = sample_ui("1", "Notes");
        let _ = bridge.on_hid(
            &HidEvent { user_data_tag: 0, kind: HidEventKind::KeyDown { keycode: 0 }, front_app: "Notes".into(), ts_ms: 1_000 },
            &pre,
        );
        assert_eq!(bridge.tick(4_500, &pre), HandoffAction::HoldYielded);
        let long_post = UiDigest {
            app: "Pages".into(),
            window_title: "Quarterly Forecast".into(),
            fields: vec![
                FieldState { label: "Quantity".into(), value: "999999".into() },
                FieldState { label: "Summary".into(), value: "A".repeat(220) },
            ],
        };
        match bridge.tick(6_200, &long_post) {
            HandoffAction::ResumeWithUserDelta(msg) => {
                assert!(msg.len() <= 180, "len={}", msg.len());
                assert!(msg.ends_with("...]"));
            }
            other => panic!("expected ResumeWithUserDelta, got {other:?}"),
        }
    }

    #[test]
    fn tap_takeover_and_live_resume_emits_real_ui_delta() {
        let mut bridge = YieldReanchorBridge::new(12.0, 5_000);
        let pre = UiDigest {
            app: "Notes".into(),
            window_title: "Draft".into(),
            fields: vec![FieldState {
                label: "Recipient".into(),
                value: "old@example.com".into(),
            }],
        };
        let post = UiDigest {
            app: "Notes".into(),
            window_title: "Final".into(),
            fields: vec![FieldState {
                label: "Recipient".into(),
                value: "new@example.com".into(),
            }],
        };
        let ev = HidEvent {
            user_data_tag: 0,
            kind: HidEventKind::KeyDown { keycode: 36 },
            front_app: "Notes".into(),
            ts_ms: 100,
        };
        assert_eq!(
            bridge.on_hid(&ev, &pre),
            HandoffAction::PauseForUser { reason: "you typed" }
        );
        match bridge.explicit_resume(&post) {
            HandoffAction::ResumeWithUserDelta(msg) => {
                assert!(msg.contains("switched window to 'Final'"), "got {msg}");
                assert!(msg.contains("Recipient 'old@example.com' -> 'new@example.com'"), "got {msg}");
                assert!(msg.len() <= 180);
            }
            other => panic!("expected ResumeWithUserDelta, got {other:?}"),
        }
    }
}
