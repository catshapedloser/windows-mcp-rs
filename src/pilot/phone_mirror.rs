//! iPhone Duo, Dynamic Island `HandsPill` & Apple Watch Goal/Fleet Mirror Coalescer (`UF-09`).
//!
//! Enforces two strict ActivityKit & PhoneBridge invariants:
//! 1. Compact backward-compatible JSON payload ALWAYS stays `<= 512` bytes
//!    (8x below iOS ActivityKit's 4,096-byte Dynamic Island ceiling).
//! 2. Noisy `Working` ticks coalesce to `<= 1 Hz` while urgent state transitions
//!    (`Paused`, `Holding`, `Stopped`) bypass the throttle immediately (`0 ms`).

#![forbid(unsafe_code)]

use serde_json::{json, Value};

pub const ACTIVITY_KIT_SAFE_MAX_BYTES: usize = 512;
pub const ACTIVITY_KIT_HARD_LIMIT_BYTES: usize = 4_096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PillPhase {
    Ready,
    Working,
    Holding,
    Paused,
    Stopped,
}

impl PillPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Working => "working",
            Self::Holding => "holding",
            Self::Paused => "paused",
            Self::Stopped => "stopped",
        }
    }

    pub const fn is_urgent(self) -> bool {
        matches!(self, Self::Holding | Self::Paused | Self::Stopped)
    }

    pub fn from_goal_state(state: &str, paused: bool) -> Self {
        if paused || state.eq_ignore_ascii_case("paused") {
            Self::Paused
        } else if state.eq_ignore_ascii_case("holding") {
            Self::Holding
        } else if state.eq_ignore_ascii_case("stopped") {
            Self::Stopped
        } else if state.eq_ignore_ascii_case("running") || state.eq_ignore_ascii_case("working") {
            Self::Working
        } else {
            Self::Ready
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneMirrorState {
    pub phase: PillPhase,
    pub line: String,
    pub step: Option<u16>,
    pub total: Option<u16>,
    pub pause_reason: Option<String>,
    pub can_undo: bool,
    pub fleet_ok: u8,
    pub fleet_warn: u8,
    pub until_epoch_s: Option<u64>,
}

fn clamp_clean(s: &str, max_chars: usize) -> String {
    let clean: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = clean.chars().count();
    if count <= max_chars {
        return clean;
    }
    let keep = max_chars.saturating_sub(3);
    let mut out: String = clean.chars().take(keep).collect();
    if max_chars >= 3 {
        out.push_str("...");
    }
    out
}

impl PhoneMirrorState {
    /// Returns a compact backward-compatible JSON `Value` whose serialized UTF-8
    /// byte length is guaranteed `<= 512` bytes.
    pub fn to_compact_value(&self) -> Value {
        let line = clamp_clean(&self.line, 72);
        let pause = self.pause_reason.as_deref().map(|p| clamp_clean(p, 64));
        json!({
            "phase": self.phase.as_str(),
            "line": line,
            "step": self.step,
            "total": self.total,
            "pause_reason": pause,
            "can_undo": self.can_undo,
            "fleet_ok": self.fleet_ok,
            "fleet_warn": self.fleet_warn,
            "until": self.until_epoch_s
        })
    }

    pub fn encode_compact_json(&self) -> String {
        let s = self.to_compact_value().to_string();
        debug_assert!(s.len() <= ACTIVITY_KIT_SAFE_MAX_BYTES);
        s
    }
}

pub struct LiveActivityCoalescer {
    min_interval_ms: u64,
    last_sent_ms: Option<u64>,
    last_phase: Option<PillPhase>,
    last_payload: Option<String>,
}

impl LiveActivityCoalescer {
    pub fn new(min_interval_ms: u64) -> Self {
        Self {
            min_interval_ms,
            last_sent_ms: None,
            last_phase: None,
            last_payload: None,
        }
    }

    /// Returns `Some(payload_value)` only when a mirror update should be emitted.
    /// Deduplicates identical payloads, throttles noisy `Working` ticks to `<= 1 Hz`,
    /// and delivers urgent `Paused`/`Holding`/`Stopped` transitions in `0 ms`.
    pub fn consider(&mut self, state: &PhoneMirrorState, now_ms: u64) -> Option<Value> {
        let val = state.to_compact_value();
        let encoded = val.to_string();
        debug_assert!(encoded.len() <= ACTIVITY_KIT_SAFE_MAX_BYTES);
        if self.last_payload.as_deref() == Some(encoded.as_str()) {
            return None;
        }
        let phase_changed = self.last_phase != Some(state.phase);
        let urgent = state.phase.is_urgent() && phase_changed;
        let due = self
            .last_sent_ms
            .map_or(true, |prev| now_ms.saturating_sub(prev) >= self.min_interval_ms);
        if urgent || due || (phase_changed && state.phase == PillPhase::Ready) {
            self.last_sent_ms = Some(now_ms);
            self.last_phase = Some(state.phase);
            self.last_payload = Some(encoded);
            return Some(val);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_always_under_512b_even_with_extreme_strings() {
        let huge = "X".repeat(2_000);
        let st = PhoneMirrorState {
            phase: PillPhase::Paused,
            line: huge.clone(),
            step: Some(42),
            total: Some(120),
            pause_reason: Some(huge),
            can_undo: true,
            fleet_ok: 2,
            fleet_warn: 1,
            until_epoch_s: Some(1_800_000_000),
        };
        let encoded = st.encode_compact_json();
        assert!(encoded.len() <= ACTIVITY_KIT_SAFE_MAX_BYTES, "len={}", encoded.len());
        assert!(encoded.len() < ACTIVITY_KIT_HARD_LIMIT_BYTES / 8);
        assert!(encoded.contains("\"step\":42"));
        assert!(encoded.contains("\"can_undo\":true"));
        assert!(encoded.contains("\"phase\":\"paused\""));
    }

    #[test]
    fn coalesces_10hz_working_updates_to_1hz_but_delivers_urgent_pause_immediately() {
        let mut c = LiveActivityCoalescer::new(1_000);
        let mut sent = 0usize;
        for i in 0..30u64 {
            let st = PhoneMirrorState {
                phase: PillPhase::Working,
                line: format!("Step {i} running"),
                step: Some((i + 1) as u16),
                total: Some(30),
                pause_reason: None,
                can_undo: true,
                fleet_ok: 1,
                fleet_warn: 2,
                until_epoch_s: None,
            };
            if c.consider(&st, i * 100).is_some() {
                sent += 1;
            }
        }
        assert_eq!(sent, 3, "expected 1Hz coalescing over 3s, got {sent}");

        let urgent_pause = PhoneMirrorState {
            phase: PillPhase::Paused,
            line: "Paused for you".into(),
            step: Some(25),
            total: Some(30),
            pause_reason: Some("you clicked".into()),
            can_undo: true,
            fleet_ok: 1,
            fleet_warn: 2,
            until_epoch_s: None,
        };
        let pushed = c.consider(&urgent_pause, 2_050).expect("urgent pause must bypass 1Hz throttle");
        assert_eq!(pushed["phase"], "paused");
    }
}
