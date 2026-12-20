//! Voice-to-Action Latency Telemetry & Adaptive Endpointing Governor (`AF-36`).
//!
//! Tracks exact per-stage voice-to-action milliseconds (`stt_final_ms`,
//! `endpoint_hold_ms`, `model_ttft_ms`, `first_action_ms`, `total_ms`) in a
//! bounded 240-sample ring buffer per `ExecutionLane` and adaptively tunes
//! `ZeroCutVoiceStitcher`'s `soft_hold_ms` inside `[450 ms, 1200 ms]`:
//! - Never drops below `eagerness::HIGH_FAST_EAR_FLOOR_MS` (`450 ms`).
//! - Never exceeds `1200 ms`.
//! - Rejects corrupted clock-jump outliers (`> 60_000 ms`).
//! - Never blocks instant `0 ms` commands (`stop`, `pause`, `undo`).

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

pub const HOLD_FLOOR_MS: u64 = super::eagerness::HIGH_FAST_EAR_FLOOR_MS;
pub const HOLD_CEILING_MS: u64 = 1_200;
pub const MAX_VALID_LATENCY_MS: u64 = 60_000;
pub const RING_CAPACITY: usize = 240;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionLane {
    ZeroTokenMacro,
    LocalModel,
    CloudModel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnLatencySample {
    pub lane: ExecutionLane,
    pub stt_final_ms: u64,
    pub endpoint_hold_ms: u64,
    pub model_ttft_ms: u64,
    pub first_action_ms: u64,
    pub premature_cut: bool,
    pub clean_dispatch: bool,
}

impl TurnLatencySample {
    pub fn total_ms(&self) -> u64 {
        self.stt_final_ms
            .saturating_add(self.endpoint_hold_ms)
            .saturating_add(self.model_ttft_ms)
            .saturating_add(self.first_action_ms)
    }

    pub fn is_valid(&self) -> bool {
        self.stt_final_ms <= MAX_VALID_LATENCY_MS
            && self.endpoint_hold_ms <= MAX_VALID_LATENCY_MS
            && self.model_ttft_ms <= MAX_VALID_LATENCY_MS
            && self.first_action_ms <= MAX_VALID_LATENCY_MS
            && self.total_ms() <= MAX_VALID_LATENCY_MS * 2
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PercentileStats {
    pub count: usize,
    pub p50_ms: u64,
    pub p95_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatencyGovernorSnapshot {
    pub current_soft_hold_ms: u64,
    pub total_samples: usize,
    pub rejected_outliers: u64,
    pub premature_cut_count: u64,
    pub all_turns: PercentileStats,
    pub macro_turns: PercentileStats,
    pub local_turns: PercentileStats,
    pub cloud_turns: PercentileStats,
}

pub struct VoiceLatencyGovernor {
    ring: VecDeque<TurnLatencySample>,
    current_soft_hold_ms: u64,
    clean_streak: u32,
    rejected_outliers: u64,
    premature_cut_count: u64,
}

impl Default for VoiceLatencyGovernor {
    fn default() -> Self {
        Self::new(650)
    }
}

fn compute_percentiles(mut vals: Vec<u64>) -> PercentileStats {
    let n = vals.len();
    if n == 0 {
        return PercentileStats {
            count: 0,
            p50_ms: 0,
            p95_ms: 0,
        };
    }
    vals.sort_unstable();
    let p50 = vals[(n - 1) * 50 / 100];
    let p95 = vals[(n - 1) * 95 / 100];
    PercentileStats {
        count: n,
        p50_ms: p50,
        p95_ms: p95,
    }
}

impl VoiceLatencyGovernor {
    pub fn new(initial_hold_ms: u64) -> Self {
        Self {
            ring: VecDeque::with_capacity(RING_CAPACITY),
            current_soft_hold_ms: initial_hold_ms.clamp(HOLD_FLOOR_MS, HOLD_CEILING_MS),
            clean_streak: 0,
            rejected_outliers: 0,
            premature_cut_count: 0,
        }
    }

    pub fn current_soft_hold_ms(&self) -> u64 {
        self.current_soft_hold_ms
    }

    /// Records a completed turn and returns the updated clamped `soft_hold_ms`.
    pub fn record_turn(&mut self, sample: TurnLatencySample) -> u64 {
        if !sample.is_valid() {
            self.rejected_outliers += 1;
            return self.current_soft_hold_ms;
        }
        if self.ring.len() == RING_CAPACITY {
            self.ring.pop_front();
        }
        self.ring.push_back(sample);

        if sample.premature_cut {
            self.premature_cut_count += 1;
            self.clean_streak = 0;
            self.current_soft_hold_ms =
                (self.current_soft_hold_ms + 75).clamp(HOLD_FLOOR_MS, HOLD_CEILING_MS);
        } else if sample.clean_dispatch {
            self.clean_streak += 1;
            if self.clean_streak >= 8 {
                self.clean_streak = 0;
                self.current_soft_hold_ms = self
                    .current_soft_hold_ms
                    .saturating_sub(25)
                    .clamp(HOLD_FLOOR_MS, HOLD_CEILING_MS);
            }
        }
        self.current_soft_hold_ms
    }

    pub fn snapshot(&self) -> LatencyGovernorSnapshot {
        let mut all = Vec::with_capacity(self.ring.len());
        let mut mac = Vec::new();
        let mut loc = Vec::new();
        let mut cld = Vec::new();
        for s in &self.ring {
            let t = s.total_ms();
            all.push(t);
            match s.lane {
                ExecutionLane::ZeroTokenMacro => mac.push(t),
                ExecutionLane::LocalModel => loc.push(t),
                ExecutionLane::CloudModel => cld.push(t),
            }
        }
        LatencyGovernorSnapshot {
            current_soft_hold_ms: self.current_soft_hold_ms,
            total_samples: self.ring.len(),
            rejected_outliers: self.rejected_outliers,
            premature_cut_count: self.premature_cut_count,
            all_turns: compute_percentiles(all),
            macro_turns: compute_percentiles(mac),
            local_turns: compute_percentiles(loc),
            cloud_turns: compute_percentiles(cld),
        }
    }

    pub fn status_json(&self) -> Value {
        let s = self.snapshot();
        json!({
            "current_soft_hold_ms": s.current_soft_hold_ms,
            "hold_floor_ms": HOLD_FLOOR_MS,
            "hold_ceiling_ms": HOLD_CEILING_MS,
            "total_samples": s.total_samples,
            "rejected_outliers": s.rejected_outliers,
            "premature_cut_count": s.premature_cut_count,
            "all_turns": s.all_turns,
            "macro_turns": s.macro_turns,
            "local_turns": s.local_turns,
            "cloud_turns": s.cloud_turns,
        })
    }
}

pub fn global_latency_governor() -> &'static Mutex<VoiceLatencyGovernor> {
    static GOV: OnceLock<Mutex<VoiceLatencyGovernor>> = OnceLock::new();
    GOV.get_or_init(|| Mutex::new(VoiceLatencyGovernor::default()))
}

pub fn record_global_turn_latency(sample: TurnLatencySample) -> u64 {
    global_latency_governor()
        .lock()
        .map(|mut g| g.record_turn(sample))
        .unwrap_or(650)
}

pub fn current_global_soft_hold_ms() -> u64 {
    global_latency_governor()
        .lock()
        .map(|g| g.current_soft_hold_ms())
        .unwrap_or(650)
}

pub fn latency_governor_status_json() -> Value {
    global_latency_governor()
        .lock()
        .map(|g| g.status_json())
        .unwrap_or_else(|_| json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn governor_adapts_within_bounds_and_rejects_outliers() {
        let mut gov = VoiceLatencyGovernor::new(650);

        let h1 = gov.record_turn(TurnLatencySample {
            lane: ExecutionLane::LocalModel,
            stt_final_ms: 140,
            endpoint_hold_ms: 650,
            model_ttft_ms: 180,
            first_action_ms: 45,
            premature_cut: true,
            clean_dispatch: false,
        });
        assert_eq!(h1, 725);

        for _ in 0..20 {
            gov.record_turn(TurnLatencySample {
                lane: ExecutionLane::LocalModel,
                stt_final_ms: 100,
                endpoint_hold_ms: 700,
                model_ttft_ms: 150,
                first_action_ms: 40,
                premature_cut: true,
                clean_dispatch: false,
            });
        }
        assert_eq!(gov.current_soft_hold_ms(), HOLD_CEILING_MS);

        for _ in 0..320 {
            gov.record_turn(TurnLatencySample {
                lane: ExecutionLane::ZeroTokenMacro,
                stt_final_ms: 90,
                endpoint_hold_ms: 500,
                model_ttft_ms: 0,
                first_action_ms: 18,
                premature_cut: false,
                clean_dispatch: true,
            });
        }
        assert_eq!(gov.current_soft_hold_ms(), HOLD_FLOOR_MS);

        let before = gov.snapshot();
        gov.record_turn(TurnLatencySample {
            lane: ExecutionLane::CloudModel,
            stt_final_ms: 999_999,
            endpoint_hold_ms: 500,
            model_ttft_ms: 500,
            first_action_ms: 50,
            premature_cut: true,
            clean_dispatch: false,
        });
        let after = gov.snapshot();
        assert_eq!(after.rejected_outliers, before.rejected_outliers + 1);
        assert_eq!(after.current_soft_hold_ms, HOLD_FLOOR_MS);
        assert_eq!(after.total_samples, RING_CAPACITY);
        assert!(after.macro_turns.p95_ms <= 650);
    }
}
