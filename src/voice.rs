//! Streaming Voice-to-Action & Tier-0 Verbal Abort Bridge (`[W4-03]` / `[W6-01]`).
//!
//! Processes streaming `voice_partial` and `voice_final` utterances over `POST /ui/voice`
//! or `~/.mac-mcp/overlay.sock` (fed by the native macOS `AVAudioEngine` + `SFSpeechRecognizer`
//! on-device daemon inside the signed Swift overlay helper):
//! - **Tier-0 `< 5 ms` Verbal Kill-Word Detection**: `"stop"`, `"cancel"`, `"abort"`, `"freeze"`
//!   immediately trigger `interrupt::AbortFlag::trigger_abort(AbortReason::Manual)` + `RunState::Stopped`,
//!   while `"wait"` / `"pause"` immediately pause and `"resume"` / `"continue"` resume.
//! - **Live Steering**: General finalized utterances route straight into `AgentControl::steer_queue`
//!   with RAM-only zero-retention handling (zero disk writes; buffers zeroized on wipe).
//! - **Default Mic OFF**: `mic_active` defaults to `false` until explicitly toggled via overlay pill or `/ui`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::control::{AgentControl, RunState, SteerDirective};
use crate::interrupt::{AbortFlag, AbortReason};

pub const TIER0_ABORT_KEYWORDS: &[&str] = &["stop", "cancel", "abort", "freeze"];
pub const TIER0_PAUSE_KEYWORDS: &[&str] = &["wait", "pause"];
pub const TIER0_RESUME_KEYWORDS: &[&str] = &["resume", "continue"];

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VoiceEventKind {
    Partial,
    Final,
}

impl VoiceEventKind {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "partial" | "voice_partial" => VoiceEventKind::Partial,
            _ => VoiceEventKind::Final,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Tier0Command {
    Abort,
    Pause,
    Resume,
}

#[derive(Clone, Debug, Serialize)]
pub struct VoiceOutcome {
    pub action: &'static str,
    pub kind: VoiceEventKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_keyword: Option<&'static str>,
    pub latency_us: u64,
    pub state: &'static str,
    pub takeover_state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steer_queued: Option<SteerDirective>,
    pub zero_retention: bool,
}

/// Fast word-boundary Tier-0 command detector (< 50 us).
/// Splits on non-alphanumeric boundaries so `"nonstop"` or `"awaiting"` do not false-trigger,
/// while `"stop!"`, `"please abort now"`, and `"wait a second"` match immediately.
pub fn detect_tier0_command(text: &str) -> Option<(Tier0Command, &'static str)> {
    for raw_tok in text.split(|c: char| !c.is_alphanumeric()) {
        if raw_tok.is_empty() {
            continue;
        }
        let tok = raw_tok.to_ascii_lowercase();
        for &kw in TIER0_ABORT_KEYWORDS {
            if tok == kw {
                return Some((Tier0Command::Abort, kw));
            }
        }
        for &kw in TIER0_PAUSE_KEYWORDS {
            if tok == kw {
                return Some((Tier0Command::Pause, kw));
            }
        }
        for &kw in TIER0_RESUME_KEYWORDS {
            if tok == kw {
                return Some((Tier0Command::Resume, kw));
            }
        }
    }
    None
}

/// RAM-only voice utterance & live microphone daemon state (zero disk persistence, zeroized on wipe).
pub struct VoiceBridge {
    last_partial: Mutex<Vec<u8>>,
    total_events: AtomicU64,
    total_tier0_aborts: AtomicU64,
    mic_active: AtomicBool,
    mic_status: Mutex<String>,
}

impl VoiceBridge {
    pub fn new() -> Self {
        Self {
            last_partial: Mutex::new(Vec::new()),
            total_events: AtomicU64::new(0),
            total_tier0_aborts: AtomicU64::new(0),
            mic_active: AtomicBool::new(false),
            mic_status: Mutex::new("off".to_string()),
        }
    }

    pub fn is_mic_active(&self) -> bool {
        self.mic_active.load(Ordering::Acquire)
    }

    pub fn set_mic_active(&self, active: bool) -> bool {
        self.mic_active.store(active, Ordering::Release);
        let mut st = self.mic_status.lock().unwrap_or_else(|e| e.into_inner());
        *st = if active { "listening".to_string() } else { "off".to_string() };
        active
    }

    pub fn toggle_mic(&self) -> bool {
        let prev = self.mic_active.fetch_xor(true, Ordering::AcqRel);
        let next = !prev;
        let mut st = self.mic_status.lock().unwrap_or_else(|e| e.into_inner());
        *st = if next { "listening".to_string() } else { "off".to_string() };
        next
    }

    pub fn mic_status(&self) -> String {
        self.mic_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_mic_status(&self, status: &str) {
        let trimmed = status.trim();
        let mut st = self.mic_status.lock().unwrap_or_else(|e| e.into_inner());
        *st = if trimmed.is_empty() {
            if self.is_mic_active() { "listening".to_string() } else { "off".to_string() }
        } else {
            trimmed.to_string()
        };
    }

    pub fn stats(&self) -> (u64, u64) {
        (
            self.total_events.load(Ordering::Relaxed),
            self.total_tier0_aborts.load(Ordering::Relaxed),
        )
    }

    /// Processes a streaming partial or final voice utterance with Tier-0 `< 5 ms` abort/pause
    /// precedence and zero-retention RAM handling.
    pub fn process_utterance(
        &self,
        kind: VoiceEventKind,
        text: &str,
        control: &AgentControl,
        abort_flag: &AbortFlag,
    ) -> VoiceOutcome {
        let t0 = Instant::now();
        self.total_events.fetch_add(1, Ordering::Relaxed);
        let zero_retention = crate::privacy::global().is_zero_retention();
        let trimmed = text.trim();

        if trimmed.is_empty() {
            return VoiceOutcome {
                action: "ignored",
                kind,
                matched_keyword: None,
                latency_us: t0.elapsed().as_micros() as u64,
                state: control.state().as_str(),
                takeover_state: abort_flag.takeover_state().as_str(),
                steer_queued: None,
                zero_retention,
            };
        }

        // Tier-0 verbal kill/pause/resume check runs on BOTH partial and final utterances!
        if let Some((cmd, kw)) = detect_tier0_command(trimmed) {
            let action = match cmd {
                Tier0Command::Abort => {
                    abort_flag.trigger_abort(AbortReason::Manual);
                    control.set_state(RunState::Stopped);
                    self.total_tier0_aborts.fetch_add(1, Ordering::Relaxed);
                    "abort"
                }
                Tier0Command::Pause => {
                    control.set_state(RunState::Paused);
                    "pause"
                }
                Tier0Command::Resume => {
                    abort_flag.resume();
                    control.set_state(RunState::Running);
                    "resume"
                }
            };
            self.clear_partial_zeroize();
            return VoiceOutcome {
                action,
                kind,
                matched_keyword: Some(kw),
                latency_us: t0.elapsed().as_micros() as u64,
                state: control.state().as_str(),
                takeover_state: abort_flag.takeover_state().as_str(),
                steer_queued: None,
                zero_retention,
            };
        }

        match kind {
            VoiceEventKind::Partial => {
                let mut g = self.last_partial.lock().unwrap_or_else(|e| e.into_inner());
                crate::vision_ring::zeroize_slice(&mut g);
                g.clear();
                g.extend_from_slice(trimmed.as_bytes());
                VoiceOutcome {
                    action: "partial_buffered",
                    kind,
                    matched_keyword: None,
                    latency_us: t0.elapsed().as_micros() as u64,
                    state: control.state().as_str(),
                    takeover_state: abort_flag.takeover_state().as_str(),
                    steer_queued: None,
                    zero_retention,
                }
            }
            VoiceEventKind::Final => {
                self.clear_partial_zeroize();
                let steer_queued = control.push_steer(trimmed, "voice", None);
                VoiceOutcome {
                    action: if steer_queued.is_some() { "steer" } else { "ignored" },
                    kind,
                    matched_keyword: None,
                    latency_us: t0.elapsed().as_micros() as u64,
                    state: control.state().as_str(),
                    takeover_state: abort_flag.takeover_state().as_str(),
                    steer_queued,
                    zero_retention,
                }
            }
        }
    }

    fn clear_partial_zeroize(&self) -> usize {
        let mut g = self.last_partial.lock().unwrap_or_else(|e| e.into_inner());
        let had = if g.is_empty() { 0 } else { 1 };
        crate::vision_ring::zeroize_slice(&mut g);
        g.clear();
        had
    }

    /// Scrubs RAM-only partial utterance buffer immediately.
    pub fn wipe_memory(&self) -> usize {
        self.clear_partial_zeroize()
    }
}

pub fn global_voice() -> &'static VoiceBridge {
    static VOICE: OnceLock<VoiceBridge> = OnceLock::new();
    VOICE.get_or_init(VoiceBridge::new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interrupt::TakeoverState;

    #[test]
    fn test_tier0_verbal_abort_latency_and_keyword_matching() {
        assert_eq!(detect_tier0_command("stop"), Some((Tier0Command::Abort, "stop")));
        assert_eq!(detect_tier0_command("Please STOP!"), Some((Tier0Command::Abort, "stop")));
        assert_eq!(detect_tier0_command("cancel that"), Some((Tier0Command::Abort, "cancel")));
        assert_eq!(detect_tier0_command("abort immediately"), Some((Tier0Command::Abort, "abort")));
        assert_eq!(detect_tier0_command("freeze"), Some((Tier0Command::Abort, "freeze")));
        assert_eq!(detect_tier0_command("wait a sec"), Some((Tier0Command::Pause, "wait")));
        assert_eq!(detect_tier0_command("pause"), Some((Tier0Command::Pause, "pause")));
        assert_eq!(detect_tier0_command("resume now"), Some((Tier0Command::Resume, "resume")));
        // Word-boundary check: must not false-trigger on substrings
        assert_eq!(detect_tier0_command("nonstop flight awaiting boarding"), None);

        let bridge = VoiceBridge::new();
        let ctrl = AgentControl::new("halftone");
        let flag = AbortFlag::new();

        // Streaming partial "stop" must abort in < 5ms (5000 us)
        let res = bridge.process_utterance(VoiceEventKind::Partial, "stop", &ctrl, &flag);
        assert_eq!(res.action, "abort");
        assert_eq!(res.matched_keyword, Some("stop"));
        assert!(flag.is_aborted());
        assert_eq!(flag.takeover_state(), TakeoverState::Aborted);
        assert_eq!(ctrl.state(), RunState::Stopped);
        assert!(
            res.latency_us < 5_000,
            "Tier-0 verbal abort exceeded 5ms budget: {}us",
            res.latency_us
        );

        // Resume via voice
        let res2 = bridge.process_utterance(VoiceEventKind::Final, "resume", &ctrl, &flag);
        assert_eq!(res2.action, "resume");
        assert!(!flag.is_aborted());
        assert_eq!(ctrl.state(), RunState::Running);

        // General final utterance routes to steer_queue
        let res3 = bridge.process_utterance(
            VoiceEventKind::Final,
            "Click the Submit button instead",
            &ctrl,
            &flag,
        );
        assert_eq!(res3.action, "steer");
        assert!(res3.steer_queued.is_some());
        assert_eq!(ctrl.pending_steer_count(), 1);
    }

    #[test]
    fn test_voice_partial_buffer_and_wipe_memory() {
        let bridge = VoiceBridge::new();
        let ctrl = AgentControl::new("halftone");
        let flag = AbortFlag::new();

        let p = bridge.process_utterance(VoiceEventKind::Partial, "open the settings", &ctrl, &flag);
        assert_eq!(p.action, "partial_buffered");
        assert_eq!(ctrl.pending_steer_count(), 0);
        assert_eq!(bridge.wipe_memory(), 1);
        assert_eq!(bridge.wipe_memory(), 0);
    }

    #[test]
    fn test_mic_toggle_default_off_and_status_transitions() {
        let bridge = VoiceBridge::new();
        assert!(!bridge.is_mic_active(), "Mic must default OFF at startup");
        assert_eq!(bridge.mic_status(), "off");

        assert!(bridge.toggle_mic());
        assert!(bridge.is_mic_active());
        assert_eq!(bridge.mic_status(), "listening");

        bridge.set_mic_status("permission_denied");
        assert_eq!(bridge.mic_status(), "permission_denied");

        assert!(!bridge.set_mic_active(false));
        assert!(!bridge.is_mic_active());
        assert_eq!(bridge.mic_status(), "off");
    }
}
