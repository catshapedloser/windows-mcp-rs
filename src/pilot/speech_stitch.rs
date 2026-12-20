//! Zero-Cut Continuous Voice Stitcher & Syntactic Continuation Guard (`UF-14`).
//!
//! Eliminates premature breath-split cuts ("the 'picks' case") while preserving
//! `0 ms` instant control commands (`stop`, `pause`, `undo`, `resume`):
//! - Expands bare transitive verbs (`pick`, `choose`, `email`, `add`,
//!   `remove`, `set`, `change`, `compare`, `summarize`, `check`, `read`, `save`,
//!   `export`, `copy`, `paste`, `drag`) and dangling quantifiers.
//! - Holds open or short recognizer-punctuated fragments for `650 ms` while
//!   `UF-08` Free preflight warms underneath.
//! - Stitches breath-split continuation clauses arriving within `<= 900 ms` via
//!   in-place steering and expires stale buffers cleanly across silences.

#![forbid(unsafe_code)]

const BARE_TRANSITIVE_VERBS: &[&str] = &[
    "click", "tap", "press", "open", "launch", "type", "write", "highlight",
    "circle", "underline", "draw", "find", "search", "select", "show", "tell",
    "put", "move", "make", "pick", "choose", "email", "add", "remove",
    "delete", "set", "change", "compare", "summarize", "check", "read", "save",
    "export", "copy", "paste", "drag",
];

const TRAILING_LINKS: &[&str] = &[
    "and", "or", "but", "so", "because", "then", "to", "from", "of", "for",
    "with", "in", "on", "at", "into", "between", "by", "as", "that", "which",
    "who", "about", "the", "a", "an", "my", "your", "this", "these", "those",
    "top", "first", "next", "last", "every", "some", "any", "actually", "also",
    "can", "could", "would", "should", "will",
];

const CONTINUATION_STARTERS: &[&str] = &[
    "for", "and", "or", "but", "then", "to", "with", "on", "in", "from",
    "that", "which", "actually", "instead", "not", "no", "except", "without",
    "before", "after", "into", "about", "please",
];

const INSTANT_COMMANDS: &[&str] = &[
    "stop", "cancel", "pause", "resume", "undo", "go", "send", "wait",
    "hold on", "stop now", "ok resume", "keep going", "undo that",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StitchDecision {
    HoldForContinuation { buffered: String, hold_ms: u64 },
    DispatchFinal(String),
    StitchedContinue { merged: String, steer_in_place: bool },
}

fn norm_words(s: &str) -> Vec<String> {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn is_incomplete_clause(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.ends_with("..") || trimmed.ends_with('\u{2026}') {
        return true;
    }
    let words = norm_words(trimmed);
    if words.is_empty() {
        return true;
    }
    if words.len() == 1 && BARE_TRANSITIVE_VERBS.contains(&words[0].as_str()) {
        return true;
    }
    let last = words.last().unwrap().as_str();
    TRAILING_LINKS.contains(&last)
}

pub fn starts_with_continuation(text: &str) -> bool {
    norm_words(text)
        .first()
        .is_some_and(|w| CONTINUATION_STARTERS.contains(&w.as_str()))
}

pub struct ZeroCutVoiceStitcher {
    soft_hold_ms: u64,
    post_dispatch_stitch_ms: u64,
    buffered: Option<(String, u64)>,
    last_dispatched: Option<(String, u64)>,
}

impl ZeroCutVoiceStitcher {
    pub const fn new(soft_hold_ms: u64, post_dispatch_stitch_ms: u64) -> Self {
        Self {
            soft_hold_ms,
            post_dispatch_stitch_ms,
            buffered: None,
            last_dispatched: None,
        }
    }

    pub const fn soft_hold_ms(&self) -> u64 {
        self.soft_hold_ms
    }

    /// Applies an adaptive endpointing soft-hold update from `AF-36`
    /// clamped inside `[HIGH_FAST_EAR_FLOOR_MS, 1200] ms`.
    pub fn set_soft_hold_ms(&mut self, hold_ms: u64) {
        self.soft_hold_ms = super::eagerness::clamped_adaptive_hold_ms(hold_ms);
    }

    pub fn on_recognizer_final(&mut self, raw: &str, now_ms: u64) -> StitchDecision {
        let cleaned = raw.trim();
        let norm = norm_words(cleaned).join(" ");

        if INSTANT_COMMANDS.contains(&norm.as_str()) {
            self.buffered = None;
            self.last_dispatched = None;
            return StitchDecision::DispatchFinal(cleaned.to_owned());
        }

        if let Some((prev, prev_ts)) = self.buffered.take() {
            if now_ms.saturating_sub(prev_ts) <= self.soft_hold_ms + 300 {
                let prefix = prev.trim_end_matches(&['.', '!', ',', ';'][..]);
                let merged = format!("{prefix} {cleaned}");
                if is_incomplete_clause(&merged) {
                    self.buffered = Some((merged.clone(), now_ms));
                    return StitchDecision::HoldForContinuation {
                        buffered: merged,
                        hold_ms: self.soft_hold_ms,
                    };
                }
                self.last_dispatched = Some((merged.clone(), now_ms));
                return StitchDecision::StitchedContinue {
                    merged,
                    steer_in_place: false,
                };
            }
            self.last_dispatched = Some((prev, prev_ts));
        }

        if let Some((ref prev, ts)) = self.last_dispatched {
            if now_ms.saturating_sub(ts) <= self.post_dispatch_stitch_ms
                && starts_with_continuation(cleaned)
            {
                let prefix = prev.trim_end_matches(&['.', '!', ',', ';'][..]);
                let merged = format!("{prefix} {cleaned}");
                self.last_dispatched = Some((merged.clone(), now_ms));
                return StitchDecision::StitchedContinue {
                    merged,
                    steer_in_place: true,
                };
            }
        }

        if is_incomplete_clause(cleaned) {
            self.buffered = Some((cleaned.to_owned(), now_ms));
            return StitchDecision::HoldForContinuation {
                buffered: cleaned.to_owned(),
                hold_ms: self.soft_hold_ms,
            };
        }

        let wc = norm_words(cleaned).len();
        if wc <= 5 && cleaned.ends_with('.') {
            self.buffered = Some((cleaned.to_owned(), now_ms));
            return StitchDecision::HoldForContinuation {
                buffered: cleaned.to_owned(),
                hold_ms: self.soft_hold_ms,
            };
        }

        self.last_dispatched = Some((cleaned.to_owned(), now_ms));
        StitchDecision::DispatchFinal(cleaned.to_owned())
    }

    pub fn poll_flush(&mut self, now_ms: u64) -> Option<String> {
        let (_, ts) = self.buffered.as_ref()?;
        if now_ms.saturating_sub(*ts) < self.soft_hold_ms {
            return None;
        }
        let (msg, _) = self.buffered.take()?;
        self.last_dispatched = Some((msg.clone(), now_ms));
        Some(msg)
    }

    /// Evaluates an incoming mic transcript through the `UF-16` acoustic echo
    /// guard before voice stitching: self-echo returns `None` (dropped silently),
    /// emergency pierce clears buffered fragments and dispatches immediately,
    /// and genuine mid-speech human barge-in stitches cleanly.
    pub fn on_mic_transcript_with_echo_guard(
        &mut self,
        guard: &mut super::barge_in::AcousticBargeInGuard,
        raw: &str,
        now_ms: u64,
        mic_above_tts_ratio: f32,
    ) -> Option<StitchDecision> {
        match guard.evaluate_mic_transcript(raw, now_ms, mic_above_tts_ratio) {
            super::barge_in::BargeInDecision::SuppressSelfEcho { .. } => None,
            super::barge_in::BargeInDecision::CutTtsAndExecuteImmediate { command } => {
                self.buffered = None;
                self.last_dispatched = None;
                Some(StitchDecision::DispatchFinal(command))
            }
            super::barge_in::BargeInDecision::PassThrough
            | super::barge_in::BargeInDecision::CutTtsAndSteer { .. } => {
                Some(self.on_recognizer_final(raw, now_ms))
            }
        }
    }

    /// Bridges `UF-14` continuation stitching with `AF-30` `LivePartialTargetBinder`:
    /// while a clause is held for breath-split continuation, never launches early; once
    /// stitched or finalized, evaluates the pre-bound target safely at endpointing.
    pub fn stitch_and_resolve_target(
        &mut self,
        binder: &mut super::partial_binder::LivePartialTargetBinder,
        raw: &str,
        candidates: &[super::partial_binder::UiBoxCandidate],
        ring_seq: u64,
        now_ms: u64,
        privacy_blanked: bool,
    ) -> (StitchDecision, Option<super::partial_binder::CommitLaunchDecision>) {
        let decision = self.on_recognizer_final(raw, now_ms);
        match &decision {
            StitchDecision::HoldForContinuation { buffered, .. } => {
                let _ = binder.on_partial_transcript(buffered, candidates, ring_seq, privacy_blanked);
                (decision, None)
            }
            StitchDecision::DispatchFinal(text)
            | StitchDecision::StitchedContinue { merged: text, .. } => {
                if binder.current_bound().is_none() {
                    let _ = binder.on_partial_transcript(text, candidates, ring_seq, privacy_blanked);
                }
                let launch = binder.on_commit_endpoint(text, ring_seq, 1, privacy_blanked);
                (decision, Some(launch))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solves_picks_case_and_breath_split_continuations_while_keeping_stop_instant() {
        let mut st = ZeroCutVoiceStitcher::new(650, 900);

        assert_eq!(
            st.on_recognizer_final("stop", 100),
            StitchDecision::DispatchFinal("stop".into())
        );
        assert_eq!(
            st.on_recognizer_final("actually open the quarterly budget in Excel right now", 400),
            StitchDecision::DispatchFinal(
                "actually open the quarterly budget in Excel right now".into()
            )
        );

        let d1 = st.on_recognizer_final("Find me the top picks.", 2_000);
        assert!(matches!(
            d1,
            StitchDecision::HoldForContinuation { hold_ms: 650, .. }
        ));
        assert_eq!(st.poll_flush(2_300), None);
        let d2 = st.on_recognizer_final("for this week and put them in Notes.", 2_450);
        assert_eq!(
            d2,
            StitchDecision::StitchedContinue {
                merged: "Find me the top picks for this week and put them in Notes.".into(),
                steer_in_place: false,
            }
        );

        let _ = st.on_recognizer_final("Find me the top picks.", 4_000);
        assert_eq!(
            st.on_recognizer_final("Open the full release notes in Safari now", 9_000),
            StitchDecision::DispatchFinal("Open the full release notes in Safari now".into())
        );

        let _ = st.on_recognizer_final("Open Calculator.", 12_000);
        assert_eq!(st.poll_flush(12_650), Some("Open Calculator.".into()));

        let d3 = st.on_recognizer_final("pick", 15_000);
        assert!(matches!(d3, StitchDecision::HoldForContinuation { .. }));
        let d4 = st.on_recognizer_final("the second option", 15_400);
        assert_eq!(
            d4,
            StitchDecision::StitchedContinue {
                merged: "pick the second option".into(),
                steer_in_place: false,
            }
        );

        let _ = st.on_recognizer_final("Open the quarterly budget spreadsheet in Excel now", 20_000);
        let d5 = st.on_recognizer_final("and highlight row 12", 20_700);
        assert_eq!(
            d5,
            StitchDecision::StitchedContinue {
                merged: "Open the quarterly budget spreadsheet in Excel now and highlight row 12"
                    .into(),
                steer_in_place: true,
            }
        );

        let mut guard = super::super::barge_in::AcousticBargeInGuard::new(350);
        guard.on_tts_started("I found three unread messages in Mail. Say stop anytime.");
        assert_eq!(
            st.on_mic_transcript_with_echo_guard(
                &mut guard,
                "three unread messages in Mail",
                25_000,
                f32::NAN
            ),
            None
        );
        assert_eq!(
            st.on_mic_transcript_with_echo_guard(&mut guard, "stop", 25_100, 1.0),
            Some(StitchDecision::DispatchFinal("stop".into()))
        );

        let ui = vec![
            super::super::partial_binder::UiBoxCandidate {
                target_id: 2,
                label: "Cancel".into(),
                cx: 220,
                cy: 40,
            },
            super::super::partial_binder::UiBoxCandidate {
                target_id: 3,
                label: "Send Email".into(),
                cx: 340,
                cy: 40,
            },
        ];
        let mut binder = super::super::partial_binder::LivePartialTargetBinder::new();
        let (hold_d, hold_launch) =
            st.stitch_and_resolve_target(&mut binder, "click the", &ui, 10, 30_000, false);
        assert!(matches!(hold_d, StitchDecision::HoldForContinuation { .. }));
        assert!(hold_launch.is_none(), "incomplete breath-split clause must never launch early");

        let (done_d, done_launch) =
            st.stitch_and_resolve_target(&mut binder, "Cancel button", &ui, 10, 30_300, false);
        assert!(matches!(done_d, StitchDecision::StitchedContinue { .. }));
        assert_eq!(
            done_launch,
            Some(super::super::partial_binder::CommitLaunchDecision::LaunchFastPath {
                target_id: 2,
                cx: 220,
                cy: 40,
                label: "Cancel".into(),
            })
        );
    }
}
