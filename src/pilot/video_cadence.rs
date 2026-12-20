//! Adaptive-FPS Gated Keyframe & Token-Budget Video Streamer (`AF-24`).
//!
//! Dynamically scales live perception cadence from `0 fps` (`Idle` /
//! `SkipSpinnerNoise`) to `2 fps` dirty UI crops to `4 fps` `DynamicScene`,
//! enforcing hard `privacy_blanked -> DropPrivacyBlanked` (`0` bytes emitted
//! even with `force_keyframe == true`), instant `>= 55%` scene-cut and turn
//! boundary keyframes (`200 ms` anti-spam guard), and a rolling 60 s vision
//! token budget governor across Gemini Live, OpenAI Realtime, and Local Holo4.

#![forbid(unsafe_code)]

use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MotionTier {
    Idle,
    EventOnly,
    ActiveUi,
    DynamicScene,
}

impl MotionTier {
    pub const fn min_interval_ms(self) -> u64 {
        match self {
            Self::Idle => u64::MAX,
            Self::EventOnly => 4_000,
            Self::ActiveUi => 500,
            Self::DynamicScene => 250,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FrameSignal {
    pub now_ms: u64,
    pub privacy_blanked: bool,
    pub spinner_only: bool,
    pub dirty_tiles: usize,
    pub total_tiles: usize,
    pub force_keyframe: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CadenceDecision {
    DropPrivacyBlanked,
    SkipSpinnerNoise,
    SkipUnchangedOrThrottled { tier: MotionTier },
    EmitDirtyCrop { tier: MotionTier, est_tokens: usize },
    EmitKeyframe {
        tier: MotionTier,
        est_tokens: usize,
        reason: &'static str,
    },
}

pub struct AdaptiveVideoCadence {
    full_frame_tokens: usize,
    min_crop_tokens: usize,
    budget_tokens_per_min: usize,
    tier: MotionTier,
    last_emit_ms: Option<u64>,
    last_motion_ms: u64,
    consecutive_dynamic: u8,
    window_emissions: VecDeque<(u64, usize)>,
    window_tokens: usize,
    pub total_naive_tokens: u64,
    pub total_emitted_tokens: u64,
}

impl AdaptiveVideoCadence {
    pub fn new(full_frame_tokens: usize, budget_tokens_per_min: usize) -> Self {
        Self {
            full_frame_tokens: full_frame_tokens.max(128),
            min_crop_tokens: 64,
            budget_tokens_per_min: budget_tokens_per_min.max(full_frame_tokens * 2),
            tier: MotionTier::Idle,
            last_emit_ms: None,
            last_motion_ms: 0,
            consecutive_dynamic: 0,
            window_emissions: VecDeque::with_capacity(128),
            window_tokens: 0,
            total_naive_tokens: 0,
            total_emitted_tokens: 0,
        }
    }

    pub fn tier(&self) -> MotionTier {
        self.tier
    }

    pub fn token_savings_pct(&self) -> f64 {
        if self.total_naive_tokens == 0 {
            return 0.0;
        }
        100.0 * (self.total_naive_tokens.saturating_sub(self.total_emitted_tokens)) as f64
            / self.total_naive_tokens as f64
    }

    fn prune_window(&mut self, now_ms: u64) {
        while let Some(&(ts, toks)) = self.window_emissions.front() {
            if now_ms.saturating_sub(ts) > 60_000 {
                self.window_emissions.pop_front();
                self.window_tokens = self.window_tokens.saturating_sub(toks);
            } else {
                break;
            }
        }
    }

    fn record_emit(&mut self, now_ms: u64, toks: usize) {
        self.last_emit_ms = Some(now_ms);
        self.window_emissions.push_back((now_ms, toks));
        self.window_tokens = self.window_tokens.saturating_add(toks);
        self.total_emitted_tokens = self.total_emitted_tokens.saturating_add(toks as u64);
    }

    pub fn evaluate(&mut self, sig: FrameSignal) -> CadenceDecision {
        self.prune_window(sig.now_ms);

        // Hard privacy invariant: protected screens never emit bytes or tokens.
        if sig.privacy_blanked {
            self.tier = MotionTier::Idle;
            self.consecutive_dynamic = 0;
            return CadenceDecision::DropPrivacyBlanked;
        }

        self.total_naive_tokens = self
            .total_naive_tokens
            .saturating_add(self.full_frame_tokens as u64);

        if sig.spinner_only && !sig.force_keyframe {
            return CadenceDecision::SkipSpinnerNoise;
        }

        let dirty_ratio = if sig.total_tiles == 0 {
            0.0
        } else {
            (sig.dirty_tiles.min(sig.total_tiles) as f64) / (sig.total_tiles as f64)
        };

        if dirty_ratio >= 0.15 {
            self.last_motion_ms = sig.now_ms;
            self.consecutive_dynamic = self.consecutive_dynamic.saturating_add(1);
            self.tier = if self.consecutive_dynamic >= 2 {
                MotionTier::DynamicScene
            } else {
                MotionTier::ActiveUi
            };
        } else if sig.dirty_tiles > 0 {
            self.last_motion_ms = sig.now_ms;
            self.consecutive_dynamic = 0;
            self.tier = MotionTier::ActiveUi;
        } else {
            self.consecutive_dynamic = 0;
            if sig.now_ms.saturating_sub(self.last_motion_ms) >= 1_500 {
                self.tier = MotionTier::Idle;
            } else if self.tier == MotionTier::DynamicScene {
                self.tier = MotionTier::EventOnly;
            }
        }

        let is_scene_cut = dirty_ratio >= 0.55;
        if sig.force_keyframe || is_scene_cut {
            let reason = if sig.force_keyframe {
                "turn_or_action_boundary"
            } else {
                "scene_cut"
            };
            let can_full = self.window_tokens.saturating_add(self.full_frame_tokens)
                <= self.budget_tokens_per_min;
            let force_not_spam = self
                .last_emit_ms
                .map_or(true, |last| sig.now_ms.saturating_sub(last) >= 200);
            if can_full || (sig.force_keyframe && force_not_spam) {
                let toks = self.full_frame_tokens;
                self.record_emit(sig.now_ms, toks);
                return CadenceDecision::EmitKeyframe {
                    tier: self.tier,
                    est_tokens: toks,
                    reason,
                };
            }
        }

        if sig.dirty_tiles == 0 {
            return CadenceDecision::SkipUnchangedOrThrottled { tier: self.tier };
        }

        let budget_pressure =
            self.window_tokens.saturating_mul(5) >= self.budget_tokens_per_min.saturating_mul(4);
        let effective_interval = if budget_pressure {
            self.tier.min_interval_ms().saturating_mul(2)
        } else {
            self.tier.min_interval_ms()
        };
        if let Some(last) = self.last_emit_ms {
            if sig.now_ms.saturating_sub(last) < effective_interval {
                return CadenceDecision::SkipUnchangedOrThrottled { tier: self.tier };
            }
        }

        let est_tokens = ((self.full_frame_tokens as f64 * dirty_ratio).ceil() as usize)
            .clamp(self.min_crop_tokens, self.full_frame_tokens);
        if self.window_tokens.saturating_add(est_tokens) > self.budget_tokens_per_min {
            return CadenceDecision::SkipUnchangedOrThrottled { tier: self.tier };
        }

        self.record_emit(sig.now_ms, est_tokens);
        CadenceDecision::EmitDirtyCrop {
            tier: self.tier,
            est_tokens,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_privacy_spinner_immunity_adaptive_tiers_and_token_budget() {
        let mut cad = AdaptiveVideoCadence::new(1024, 12_000);

        assert_eq!(
            cad.evaluate(FrameSignal {
                now_ms: 100,
                privacy_blanked: true,
                spinner_only: false,
                dirty_tiles: 64,
                total_tiles: 64,
                force_keyframe: true,
            }),
            CadenceDecision::DropPrivacyBlanked
        );
        assert_eq!(cad.total_emitted_tokens, 0);

        assert_eq!(
            cad.evaluate(FrameSignal {
                now_ms: 200,
                privacy_blanked: false,
                spinner_only: true,
                dirty_tiles: 2,
                total_tiles: 64,
                force_keyframe: false,
            }),
            CadenceDecision::SkipSpinnerNoise
        );

        let d_ui = cad.evaluate(FrameSignal {
            now_ms: 300,
            privacy_blanked: false,
            spinner_only: false,
            dirty_tiles: 4,
            total_tiles: 64,
            force_keyframe: false,
        });
        assert_eq!(
            d_ui,
            CadenceDecision::EmitDirtyCrop {
                tier: MotionTier::ActiveUi,
                est_tokens: 64
            }
        );

        assert_eq!(
            cad.evaluate(FrameSignal {
                now_ms: 1_000,
                privacy_blanked: false,
                spinner_only: false,
                dirty_tiles: 40,
                total_tiles: 64,
                force_keyframe: false,
            }),
            CadenceDecision::EmitKeyframe {
                tier: MotionTier::ActiveUi,
                est_tokens: 1024,
                reason: "scene_cut"
            }
        );

        let d_dyn = cad.evaluate(FrameSignal {
            now_ms: 1_300,
            privacy_blanked: false,
            spinner_only: false,
            dirty_tiles: 16,
            total_tiles: 64,
            force_keyframe: false,
        });
        assert!(matches!(
            d_dyn,
            CadenceDecision::EmitDirtyCrop {
                tier: MotionTier::DynamicScene,
                ..
            }
        ));
        assert_eq!(cad.tier(), MotionTier::DynamicScene);

        assert_eq!(
            cad.evaluate(FrameSignal {
                now_ms: 3_000,
                privacy_blanked: false,
                spinner_only: false,
                dirty_tiles: 0,
                total_tiles: 64,
                force_keyframe: false,
            }),
            CadenceDecision::SkipUnchangedOrThrottled {
                tier: MotionTier::Idle
            }
        );
        assert!(cad.token_savings_pct() > 60.0);
    }
}
