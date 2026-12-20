//! Adaptive Quiet/Verbose Voice Pacing & Instant Confirmation Rhythm (`UF-21`).
//!
//! Tailors spoken confirmations dynamically to speaking tempo, active media,
//! quiet/focus mode, and step reversibility:
//! 1) Hard safety override: `Committing` countdowns, step failures, and ambiguities
//!    ALWAYS emit `UrgentSpokenAlert` (never silenced by music, Focus mode, or rapid pace).
//! 2) Rapid chained reversible commands (`gap < 4_000 ms`), fast speaking tempo (`>= 175 wpm`),
//!    active media playback, or quiet focus mode emit `SilentChimeOnly` (`<= 120 ms` chime).
//! 3) Anti-nag cooldown (`2_500 ms`) prevents back-to-back routine chatter while delivering
//!    crisp `<= 8`-word `TerseSpoken` updates trimmed of dangling trailing prepositions/articles.

#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafetyClass {
    Free,
    Undoable,
    Committing,
}

#[derive(Clone, Debug)]
pub struct PacingContext {
    pub now_ms: u64,
    pub safety: SafetyClass,
    pub outcome_failed: bool,
    pub ambiguous: bool,
    pub media_playing: bool,
    pub focus_quiet_mode: bool,
    pub gap_since_last_cmd_ms: u64,
    pub user_words_per_min: u16,
    pub is_goal_milestone: bool,
    pub countdown_s: Option<u8>,
    pub draft_message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PacingDirective {
    /// Crisp `<= 120 ms` gentle chime, 0 spoken words (rapid chains, music, focus mode).
    SilentChimeOnly { reason: &'static str },
    /// Brief `<= 8`-word spoken confirmation trimmed of dangling trailing connectors.
    TerseSpoken { text: String },
    /// Never-silenced `<= 16`-word spoken alert for Committing countdowns, errors, or ambiguity.
    UrgentSpokenAlert { countdown_s: Option<u8>, text: String },
}

const DANGLING_TAILS: &[&str] = &[
    "for", "to", "in", "on", "at", "of", "the", "a", "an", "and", "or", "with", "by", "from",
];

fn clamp_words_ascii(raw: &str, max_words: usize) -> String {
    let mut words: Vec<String> = raw
        .split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_ascii() && !c.is_ascii_control())
                .collect::<String>()
        })
        .filter(|w| !w.is_empty())
        .collect();
    let truncated = words.len() > max_words;
    words.truncate(max_words);
    if truncated {
        while words.len() > 2 {
            let last_clean = words
                .last()
                .unwrap()
                .trim_matches(|c: char| !c.is_ascii_alphanumeric())
                .to_ascii_lowercase();
            if DANGLING_TAILS.contains(&last_clean.as_str()) {
                words.pop();
            } else {
                break;
            }
        }
    }
    words.join(" ")
}

pub struct VoicePacingArbiter {
    rapid_chain_ms: u64,
    anti_nag_cooldown_ms: u64,
    fast_tempo_wpm: u16,
    last_non_urgent_spoken_ms: Option<u64>,
    chime_count: u64,
    terse_count: u64,
    urgent_count: u64,
}

impl Default for VoicePacingArbiter {
    fn default() -> Self {
        Self::new(4_000, 2_500, 175)
    }
}

impl VoicePacingArbiter {
    pub const fn new(rapid_chain_ms: u64, anti_nag_cooldown_ms: u64, fast_tempo_wpm: u16) -> Self {
        Self {
            rapid_chain_ms,
            anti_nag_cooldown_ms,
            fast_tempo_wpm,
            last_non_urgent_spoken_ms: None,
            chime_count: 0,
            terse_count: 0,
            urgent_count: 0,
        }
    }

    pub fn decide(&mut self, ctx: &PacingContext) -> PacingDirective {
        // Hard safety override: Committing countdowns, failures, and ambiguities ALWAYS speak.
        if ctx.safety == SafetyClass::Committing || ctx.outcome_failed || ctx.ambiguous {
            self.urgent_count = self.urgent_count.saturating_add(1);
            let text = clamp_words_ascii(&ctx.draft_message, 16);
            return PacingDirective::UrgentSpokenAlert {
                countdown_s: ctx.countdown_s,
                text: if text.is_empty() {
                    if ctx.safety == SafetyClass::Committing {
                        "Confirming action shortly. Say stop to cancel.".into()
                    } else if ctx.outcome_failed {
                        "That step did not complete. Check the screen.".into()
                    } else {
                        "Multiple matches found. Please clarify.".into()
                    }
                } else {
                    text
                },
            };
        }

        if ctx.focus_quiet_mode || super::focus_shield::global_focus_quiet_active() {
            self.chime_count = self.chime_count.saturating_add(1);
            return PacingDirective::SilentChimeOnly {
                reason: "focus_quiet_mode",
            };
        }
        if ctx.media_playing && !ctx.is_goal_milestone {
            self.chime_count = self.chime_count.saturating_add(1);
            return PacingDirective::SilentChimeOnly {
                reason: "media_playing_non_urgent",
            };
        }
        if ctx.gap_since_last_cmd_ms < self.rapid_chain_ms
            || (ctx.user_words_per_min >= self.fast_tempo_wpm && !ctx.is_goal_milestone)
        {
            self.chime_count = self.chime_count.saturating_add(1);
            return PacingDirective::SilentChimeOnly {
                reason: "rapid_tempo_chime",
            };
        }
        if let Some(last) = self.last_non_urgent_spoken_ms {
            if ctx.now_ms.saturating_sub(last) < self.anti_nag_cooldown_ms {
                self.chime_count = self.chime_count.saturating_add(1);
                return PacingDirective::SilentChimeOnly {
                    reason: "anti_nag_cooldown",
                };
            }
        }

        self.last_non_urgent_spoken_ms = Some(ctx.now_ms);
        self.terse_count = self.terse_count.saturating_add(1);
        let terse = clamp_words_ascii(&ctx.draft_message, 8);
        PacingDirective::TerseSpoken {
            text: if terse.is_empty() { "Done.".into() } else { terse },
        }
    }

    pub fn status_json(&self) -> Value {
        json!({
            "rapid_chain_ms": self.rapid_chain_ms,
            "anti_nag_cooldown_ms": self.anti_nag_cooldown_ms,
            "fast_tempo_wpm": self.fast_tempo_wpm,
            "chime_count": self.chime_count,
            "terse_count": self.terse_count,
            "urgent_count": self.urgent_count,
        })
    }
}

pub fn global_voice_pacing() -> &'static Mutex<VoicePacingArbiter> {
    static PACING: OnceLock<Mutex<VoicePacingArbiter>> = OnceLock::new();
    PACING.get_or_init(|| Mutex::new(VoicePacingArbiter::default()))
}

pub fn voice_pacing_status_json() -> Value {
    global_voice_pacing()
        .lock()
        .map(|p| p.status_json())
        .unwrap_or_else(|_| json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_ctx(now_ms: u64) -> PacingContext {
        PacingContext {
            now_ms,
            safety: SafetyClass::Undoable,
            outcome_failed: false,
            ambiguous: false,
            media_playing: false,
            focus_quiet_mode: false,
            gap_since_last_cmd_ms: 8_000,
            user_words_per_min: 130,
            is_goal_milestone: false,
            countdown_s: None,
            draft_message: "Saved the quarterly draft in Notes cleanly for later review today."
                .into(),
        }
    }

    #[test]
    fn silences_rapid_or_media_safe_turns_enforces_anti_nag_and_always_speaks_committing_or_errors()
    {
        let mut arb = VoicePacingArbiter::new(4_000, 2_500, 175);

        let d1 = arb.decide(&base_ctx(10_000));
        assert_eq!(
            d1,
            PacingDirective::TerseSpoken {
                text: "Saved the quarterly draft in Notes cleanly".into(),
            }
        );

        assert_eq!(
            arb.decide(&base_ctx(11_000)),
            PacingDirective::SilentChimeOnly {
                reason: "anti_nag_cooldown"
            }
        );

        let mut rapid = base_ctx(20_000);
        rapid.gap_since_last_cmd_ms = 1_500;
        assert_eq!(
            arb.decide(&rapid),
            PacingDirective::SilentChimeOnly {
                reason: "rapid_tempo_chime"
            }
        );

        let mut media_safe = base_ctx(30_000);
        media_safe.media_playing = true;
        assert_eq!(
            arb.decide(&media_safe),
            PacingDirective::SilentChimeOnly {
                reason: "media_playing_non_urgent"
            }
        );

        let mut media_commit = media_safe;
        media_commit.focus_quiet_mode = true;
        media_commit.safety = SafetyClass::Committing;
        media_commit.countdown_s = Some(5);
        media_commit.draft_message = "Sending email to Sam in 5 seconds. Say stop to cancel.".into();
        assert!(matches!(
            arb.decide(&media_commit),
            PacingDirective::UrgentSpokenAlert {
                countdown_s: Some(5),
                ref text
            } if text.split_whitespace().count() <= 16
        ));

        let mut fail_ctx = base_ctx(40_000);
        fail_ctx.focus_quiet_mode = true;
        fail_ctx.outcome_failed = true;
        fail_ctx.draft_message = "Could not find Export button.".into();
        assert!(matches!(
            arb.decide(&fail_ctx),
            PacingDirective::UrgentSpokenAlert { .. }
        ));
    }
}
