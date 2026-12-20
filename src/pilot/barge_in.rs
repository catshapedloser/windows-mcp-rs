//! Full-Duplex Acoustic Echo Guard & Instant Mid-Speech Barge-In (`UF-16`).
//!
//! Preserves music-safe listening (no VoiceProcessingIO ducking) while preventing
//! Pilot's own speaker TTS from self-triggering the microphone:
//! - Suppresses `>= 0.65` token-overlap TTS bleed during active speech and a
//!   `350 ms` reverb tail (`f32::NAN`-safe RMS energy guard).
//! - Guarantees `0 ms` instant pierce on emergency/control commands (`stop`,
//!   `pause`, `wait`, `cancel`, `undo`, `actually`, `no wait`) even if Pip spoke
//!   the word `"stop"`.
//! - Cuts TTS immediately on genuine human mid-speech barge-in while preserving
//!   reversible in-flight context (`keep_reversible_context: true`).

#![forbid(unsafe_code)]

use std::collections::VecDeque;

const LEADING_PIERCE_WORDS: &[&str] = &["stop", "pause", "wait", "cancel", "undo"];

const INSTANT_PIERCE_PHRASES: &[&str] = &[
    "stop",
    "stop now",
    "stop it",
    "stop right now",
    "pause",
    "wait",
    "cancel",
    "undo",
    "hold on",
    "no wait",
    "wait no",
    "actually",
    "never mind",
    "scratch that",
    "shut up",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BargeInDecision {
    PassThrough,
    SuppressSelfEcho { overlap_pct: u8 },
    CutTtsAndExecuteImmediate { command: String },
    CutTtsAndSteer {
        keep_reversible_context: bool,
        hud_badge: &'static str,
    },
}

#[derive(Clone, Debug)]
struct SpokenSegment {
    tokens: Vec<String>,
    ended_ms: Option<u64>,
}

fn norm_tokens(s: &str) -> Vec<String> {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

pub struct AcousticBargeInGuard {
    reverb_tail_ms: u64,
    echo_overlap_threshold: f64,
    tts_active: bool,
    recent_tts: VecDeque<SpokenSegment>,
}

impl Default for AcousticBargeInGuard {
    fn default() -> Self {
        Self::new(350)
    }
}

impl AcousticBargeInGuard {
    pub fn new(reverb_tail_ms: u64) -> Self {
        Self {
            reverb_tail_ms,
            echo_overlap_threshold: 0.65,
            tts_active: false,
            recent_tts: VecDeque::with_capacity(4),
        }
    }

    pub fn on_tts_started(&mut self, spoken_text: &str) {
        self.tts_active = true;
        let tokens = norm_tokens(spoken_text);
        if self.recent_tts.len() >= 3 {
            self.recent_tts.pop_front();
        }
        self.recent_tts.push_back(SpokenSegment {
            tokens,
            ended_ms: None,
        });
    }

    pub fn on_tts_ended(&mut self, now_ms: u64) {
        self.tts_active = false;
        if let Some(last) = self.recent_tts.back_mut() {
            if last.ended_ms.is_none() {
                last.ended_ms = Some(now_ms);
            }
        }
    }

    pub fn is_in_echo_window(&self, now_ms: u64) -> bool {
        if self.tts_active {
            return true;
        }
        self.recent_tts.iter().rev().any(|seg| {
            seg.ended_ms
                .is_some_and(|end| now_ms.saturating_sub(end) <= self.reverb_tail_ms)
        })
    }

    fn max_token_overlap(&self, heard: &[String], now_ms: u64) -> f64 {
        if heard.is_empty() {
            return 0.0;
        }
        let mut best = 0.0f64;
        for seg in &self.recent_tts {
            let active_or_tail = seg.ended_ms.is_none()
                || seg
                    .ended_ms
                    .is_some_and(|end| now_ms.saturating_sub(end) <= self.reverb_tail_ms);
            if !active_or_tail || seg.tokens.is_empty() {
                continue;
            }
            let matched = heard.iter().filter(|w| seg.tokens.contains(w)).count();
            let ratio = matched as f64 / heard.len() as f64;
            if ratio > best {
                best = ratio;
            }
        }
        best
    }

    pub fn evaluate_mic_transcript(
        &mut self,
        raw_transcript: &str,
        now_ms: u64,
        mic_above_tts_ratio: f32,
    ) -> BargeInDecision {
        let heard = norm_tokens(raw_transcript);
        if heard.is_empty() {
            return BargeInDecision::PassThrough;
        }
        if !self.is_in_echo_window(now_ms) {
            return BargeInDecision::PassThrough;
        }

        let joined = heard.join(" ");
        let leading_control = heard
            .first()
            .is_some_and(|w| LEADING_PIERCE_WORDS.contains(&w.as_str()));
        if leading_control
            || INSTANT_PIERCE_PHRASES.contains(&joined.as_str())
            || INSTANT_PIERCE_PHRASES
                .iter()
                .any(|p| p.contains(' ') && joined.starts_with(p))
        {
            self.on_tts_ended(now_ms);
            return BargeInDecision::CutTtsAndExecuteImmediate { command: joined };
        }

        let safe_ratio = if mic_above_tts_ratio.is_finite() {
            mic_above_tts_ratio
        } else {
            1.0
        };
        let overlap = self.max_token_overlap(&heard, now_ms);
        if overlap >= self.echo_overlap_threshold && safe_ratio < 2.2 {
            return BargeInDecision::SuppressSelfEcho {
                overlap_pct: (overlap * 100.0).round() as u8,
            };
        }

        if heard.len() == 1 && safe_ratio < 1.6 {
            return BargeInDecision::SuppressSelfEcho {
                overlap_pct: (overlap * 100.0).round() as u8,
            };
        }

        self.on_tts_ended(now_ms);
        BargeInDecision::CutTtsAndSteer {
            keep_reversible_context: true,
            hud_badge: "Listening...",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suppresses_tts_bleed_pierces_stop_instantly_and_cuts_tts_on_human_barge_in() {
        let mut guard = AcousticBargeInGuard::new(350);
        assert_eq!(
            guard.evaluate_mic_transcript("Open Safari", 100, 1.0),
            BargeInDecision::PassThrough
        );

        guard.on_tts_started("I found three unread messages in Mail. Say stop anytime.");
        assert!(matches!(
            guard.evaluate_mic_transcript("found three unread messages in Mail", 500, f32::NAN),
            BargeInDecision::SuppressSelfEcho { overlap_pct } if overlap_pct >= 90
        ));

        assert_eq!(
            guard.evaluate_mic_transcript("stop", 600, 1.0),
            BargeInDecision::CutTtsAndExecuteImmediate {
                command: "stop".into()
            }
        );

        guard.on_tts_started("Opening the quarterly spreadsheet in Microsoft Excel now.");
        assert_eq!(
            guard.evaluate_mic_transcript("actually open Numbers instead", 1_000, 1.4),
            BargeInDecision::CutTtsAndSteer {
                keep_reversible_context: true,
                hud_badge: "Listening...",
            }
        );

        guard.on_tts_started("Saved draft to Notes.");
        guard.on_tts_ended(2_000);
        assert!(matches!(
            guard.evaluate_mic_transcript("saved draft to notes", 2_250, 0.9),
            BargeInDecision::SuppressSelfEcho { .. }
        ));
        assert_eq!(
            guard.evaluate_mic_transcript("saved draft to notes", 2_400, 0.9),
            BargeInDecision::PassThrough
        );

        // Leading control word pierces at 0 ms ("stop open Safari"), while mid-sentence
        // echo containing "stop" ("I won't stop") stays suppressed!
        guard.on_tts_started("I won't stop reading your inbox until finished.");
        assert!(matches!(
            guard.evaluate_mic_transcript("I won't stop", 3_000, 1.0),
            BargeInDecision::SuppressSelfEcho { .. }
        ));
        assert_eq!(
            guard.evaluate_mic_transcript("stop open Safari", 3_050, 1.0),
            BargeInDecision::CutTtsAndExecuteImmediate {
                command: "stop open safari".into()
            }
        );
    }
}
