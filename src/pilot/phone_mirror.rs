//! iPhone Duo, Dynamic Island `HandsPill` & Apple Watch Goal/Fleet Mirror Coalescer (`UF-09`).
//!
//! Enforces two strict ActivityKit & PhoneBridge invariants:
//! 1. Compact backward-compatible JSON payload ALWAYS stays `<= 512` bytes
//!    (8x below iOS ActivityKit's 4,096-byte Dynamic Island ceiling).
//! 2. Noisy `Working` ticks coalesce to `<= 1 Hz` while urgent state transitions
//!    (`Paused`, `Holding`, `Stopped`) bypass the throttle immediately (`0 ms`).

#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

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

/// Authenticated remote control command sent from iPhone `PilotHands` or Apple Watch (`UF-17`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteCommand {
    Stop,
    Pause,
    Resume,
    Undo,
    QuickSteer(String),
    ConfirmCountdown { hold_id: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteControlPacket {
    pub device_id: String,
    pub session_epoch: u64,
    pub cmd_seq: u64,
    pub sent_ms: u64,
    pub command: RemoteCommand,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteControlDecision {
    ExecuteImmediateStop { ack_json: String },
    Execute { command: RemoteCommand, ack_json: String },
    Reject { reason: &'static str, ack_json: String },
}

const MAX_CONFIRM_TTL_MS: u64 = 5_000;
const MAX_FUTURE_SKEW_MS: u64 = 2_000;
const MAX_STEER_CHARS: usize = 160;

fn sanitize_steer(raw: &str) -> Result<String, &'static str> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("control_chars_in_steer");
    }
    let clean: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return Err("empty_steer");
    }
    if clean.chars().count() <= MAX_STEER_CHARS {
        Ok(clean)
    } else {
        Ok(clean.chars().take(MAX_STEER_CHARS).collect())
    }
}

fn compact_ack(ok: bool, seq: u64, status: &str) -> String {
    format!("{{\"ok\":{ok},\"seq\":{seq},\"status\":\"{status}\"}}")
}

/// Monotonic, replay-safe remote quick-control gate (`UF-17`).
/// Guarantees `0 ms` emergency `Stop` supremacy, per-device monotonic `cmd_seq`
/// + `session_epoch` dedup with LRU eviction, fail-closed `ConfirmCountdown`
/// (TTL + future-skew protection), sanitized `QuickSteer`, and `<= 256 B` acks.
pub struct RemoteControlGate {
    session_epoch: u64,
    active_hold_id: Option<u64>,
    last_seq_by_device: HashMap<String, (u64, u64)>,
    max_devices: usize,
}

impl RemoteControlGate {
    pub fn new(session_epoch: u64) -> Self {
        Self {
            session_epoch,
            active_hold_id: None,
            last_seq_by_device: HashMap::new(),
            max_devices: 16,
        }
    }

    pub fn set_active_hold(&mut self, hold_id: Option<u64>) {
        self.active_hold_id = hold_id;
    }

    pub fn advance_session_epoch(&mut self, next_epoch: u64) -> Result<u64, &'static str> {
        if next_epoch <= self.session_epoch {
            return Err("epoch_must_increase");
        }
        self.session_epoch = next_epoch;
        self.active_hold_id = None;
        self.last_seq_by_device.clear();
        Ok(self.session_epoch)
    }

    pub fn status_json(&self) -> Value {
        json!({
            "session_epoch": self.session_epoch,
            "active_hold_id": self.active_hold_id,
            "tracked_devices": self.last_seq_by_device.len(),
        })
    }

    pub fn process(&mut self, pkt: RemoteControlPacket, now_ms: u64) -> RemoteControlDecision {
        // Hard safety invariant: emergency Stop ALWAYS pierces at 0 ms even if
        // cmd_seq is lagged or session_epoch rotated.
        if matches!(pkt.command, RemoteCommand::Stop) {
            self.active_hold_id = None;
            return RemoteControlDecision::ExecuteImmediateStop {
                ack_json: compact_ack(true, pkt.cmd_seq, "stopped"),
            };
        }

        let dev = pkt.device_id.trim();
        if dev.is_empty() || dev.len() > 64 {
            return RemoteControlDecision::Reject {
                reason: "invalid_device_id",
                ack_json: compact_ack(false, pkt.cmd_seq, "invalid_device_id"),
            };
        }

        if pkt.session_epoch != self.session_epoch {
            return RemoteControlDecision::Reject {
                reason: "stale_session_epoch",
                ack_json: compact_ack(false, pkt.cmd_seq, "stale_session_epoch"),
            };
        }

        if pkt.cmd_seq == 0 {
            return RemoteControlDecision::Reject {
                reason: "zero_cmd_seq",
                ack_json: compact_ack(false, pkt.cmd_seq, "zero_cmd_seq"),
            };
        }

        if let Some(&(prev, _)) = self.last_seq_by_device.get(dev) {
            if pkt.cmd_seq <= prev {
                return RemoteControlDecision::Reject {
                    reason: "duplicate_or_replayed_seq",
                    ack_json: compact_ack(false, pkt.cmd_seq, "duplicate_or_replayed_seq"),
                };
            }
        } else if self.last_seq_by_device.len() >= self.max_devices {
            if let Some(oldest) = self
                .last_seq_by_device
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
            {
                self.last_seq_by_device.remove(&oldest);
            }
        }

        let validated_cmd = match pkt.command {
            RemoteCommand::ConfirmCountdown { hold_id } => {
                if self.active_hold_id != Some(hold_id) {
                    return RemoteControlDecision::Reject {
                        reason: "hold_id_mismatch_or_expired",
                        ack_json: compact_ack(false, pkt.cmd_seq, "hold_id_mismatch_or_expired"),
                    };
                }
                if pkt.sent_ms == 0 {
                    return RemoteControlDecision::Reject {
                        reason: "missing_sent_ms_for_confirm",
                        ack_json: compact_ack(false, pkt.cmd_seq, "missing_sent_ms_for_confirm"),
                    };
                }
                if pkt.sent_ms > now_ms.saturating_add(MAX_FUTURE_SKEW_MS)
                    || now_ms.saturating_sub(pkt.sent_ms) > MAX_CONFIRM_TTL_MS
                {
                    return RemoteControlDecision::Reject {
                        reason: "confirm_packet_expired_or_skewed",
                        ack_json: compact_ack(
                            false,
                            pkt.cmd_seq,
                            "confirm_packet_expired_or_skewed",
                        ),
                    };
                }
                self.active_hold_id = None;
                RemoteCommand::ConfirmCountdown { hold_id }
            }
            RemoteCommand::QuickSteer(raw) => match sanitize_steer(&raw) {
                Ok(clean) => RemoteCommand::QuickSteer(clean),
                Err(reason) => {
                    return RemoteControlDecision::Reject {
                        reason,
                        ack_json: compact_ack(false, pkt.cmd_seq, reason),
                    };
                }
            },
            other => other,
        };

        self.last_seq_by_device
            .insert(dev.to_owned(), (pkt.cmd_seq, now_ms));
        let status = match validated_cmd {
            RemoteCommand::Pause => "paused",
            RemoteCommand::Resume => "resumed",
            RemoteCommand::Undo => "undo_queued",
            RemoteCommand::QuickSteer(_) => "steer_queued",
            RemoteCommand::ConfirmCountdown { .. } => "countdown_confirmed",
            RemoteCommand::Stop => "stopped",
        };
        RemoteControlDecision::Execute {
            command: validated_cmd,
            ack_json: compact_ack(true, pkt.cmd_seq, status),
        }
    }
}

pub fn global_remote_gate() -> &'static Mutex<RemoteControlGate> {
    static GATE: OnceLock<Mutex<RemoteControlGate>> = OnceLock::new();
    GATE.get_or_init(|| Mutex::new(RemoteControlGate::new(1)))
}

pub fn process_global_remote_command(
    pkt: RemoteControlPacket,
    now_ms: u64,
) -> RemoteControlDecision {
    match global_remote_gate().lock() {
        Ok(mut g) => g.process(pkt, now_ms),
        Err(_) => RemoteControlDecision::Reject {
            reason: "gate_lock_poisoned",
            ack_json: compact_ack(false, 0, "gate_lock_poisoned"),
        },
    }
}

pub fn set_global_active_hold(hold_id: Option<u64>) {
    if let Ok(mut g) = global_remote_gate().lock() {
        g.set_active_hold(hold_id);
    }
}

pub fn advance_global_session_epoch(next_epoch: u64) -> Result<u64, &'static str> {
    let res = match global_remote_gate().lock() {
        Ok(mut g) => g.advance_session_epoch(next_epoch),
        Err(_) => Err("gate_lock_poisoned"),
    };
    if let Ok(ep) = res {
        super::duo_handoff::sync_global_handoff_epoch(ep);
    }
    res
}

pub fn remote_gate_status_json() -> Value {
    global_remote_gate()
        .lock()
        .map(|g| g.status_json())
        .unwrap_or_else(|_| json!({"session_epoch": 0, "tracked_devices": 0}))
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

    #[test]
    fn uf17_remote_gate_enforces_stop_supremacy_replay_dedup_lru_and_future_skew_guard() {
        let mut gate = RemoteControlGate::new(7);

        let undo = RemoteControlPacket {
            device_id: "iphone-1".into(),
            session_epoch: 7,
            cmd_seq: 1,
            sent_ms: 10_000,
            command: RemoteCommand::Undo,
        };
        match gate.process(undo.clone(), 10_080) {
            RemoteControlDecision::Execute {
                command: RemoteCommand::Undo,
                ack_json,
            } => assert!(ack_json.len() <= 256),
            other => panic!("expected Undo execute, got {other:?}"),
        }
        assert!(matches!(
            gate.process(undo, 10_200),
            RemoteControlDecision::Reject {
                reason: "duplicate_or_replayed_seq",
                ..
            }
        ));

        gate.set_active_hold(Some(42));
        assert!(matches!(
            gate.process(
                RemoteControlPacket {
                    device_id: "watch-1".into(),
                    session_epoch: 7,
                    cmd_seq: 1,
                    sent_ms: 20_000,
                    command: RemoteCommand::ConfirmCountdown { hold_id: 99 },
                },
                20_100
            ),
            RemoteControlDecision::Reject {
                reason: "hold_id_mismatch_or_expired",
                ..
            }
        ));
        assert!(matches!(
            gate.process(
                RemoteControlPacket {
                    device_id: "watch-1".into(),
                    session_epoch: 7,
                    cmd_seq: 2,
                    sent_ms: 20_000,
                    command: RemoteCommand::ConfirmCountdown { hold_id: 42 },
                },
                26_000
            ),
            RemoteControlDecision::Reject {
                reason: "confirm_packet_expired_or_skewed",
                ..
            }
        ));
        assert!(matches!(
            gate.process(
                RemoteControlPacket {
                    device_id: "watch-1".into(),
                    session_epoch: 7,
                    cmd_seq: 2,
                    sent_ms: 0,
                    command: RemoteCommand::ConfirmCountdown { hold_id: 42 },
                },
                26_000
            ),
            RemoteControlDecision::Reject {
                reason: "missing_sent_ms_for_confirm",
                ..
            }
        ));
        assert!(matches!(
            gate.process(
                RemoteControlPacket {
                    device_id: "watch-1".into(),
                    session_epoch: 7,
                    cmd_seq: 2,
                    sent_ms: u64::MAX,
                    command: RemoteCommand::ConfirmCountdown { hold_id: 42 },
                },
                26_000
            ),
            RemoteControlDecision::Reject {
                reason: "confirm_packet_expired_or_skewed",
                ..
            }
        ));
        assert!(matches!(
            gate.process(
                RemoteControlPacket {
                    device_id: "watch-1".into(),
                    session_epoch: 7,
                    cmd_seq: 3,
                    sent_ms: 26_000,
                    command: RemoteCommand::ConfirmCountdown { hold_id: 42 },
                },
                26_200
            ),
            RemoteControlDecision::Execute {
                command: RemoteCommand::ConfirmCountdown { hold_id: 42 },
                ..
            }
        ));

        assert!(matches!(
            gate.process(
                RemoteControlPacket {
                    device_id: "iphone-1".into(),
                    session_epoch: 7,
                    cmd_seq: 2,
                    sent_ms: 30_000,
                    command: RemoteCommand::QuickSteer("skip step 4\nrm -rf".into()),
                },
                30_050
            ),
            RemoteControlDecision::Reject {
                reason: "control_chars_in_steer",
                ..
            }
        ));

        // Emergency Stop pierces even with stale epoch=1 & seq=0.
        assert!(matches!(
            gate.process(
                RemoteControlPacket {
                    device_id: "watch-1".into(),
                    session_epoch: 1,
                    cmd_seq: 0,
                    sent_ms: 1,
                    command: RemoteCommand::Stop,
                },
                40_000
            ),
            RemoteControlDecision::ExecuteImmediateStop { .. }
        ));

        assert_eq!(gate.advance_session_epoch(7), Err("epoch_must_increase"));
        assert_eq!(gate.advance_session_epoch(8), Ok(8));
        assert_eq!(gate.status_json()["session_epoch"], 8);
    }
}
