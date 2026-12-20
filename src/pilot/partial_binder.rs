//! Live Partial-ASR + `VisionRing` Speculative Target Binder (`AF-30`).
//!
//! Overlaps streaming partial voice transcripts with local AX/OCR target resolution
//! while the user is still speaking so unambiguous reversible clicks can launch on
//! endpointing without a cloud round-trip, while enforcing strict safety walls:
//! 1) Zero mutations while speaking (`on_partial_transcript` only pre-binds in RAM).
//! 2) Mid-sentence self-correction awareness (`"click Save Draft, no wait, click Cancel"`
//!    re-binds only to `"Cancel"` and bumps generation).
//! 3) Hard irreversibility lock: any word-boundary `COMMIT_WORDS` verb or target label
//!    never fast-launches and always returns `HoldForCountdown`.
//! 4) Negation/conditional fail-closed (`"don't click Cancel"`, `"if a popup shows, click Cancel"`),
//!    ambiguous twin blocking (`margin < 0.25`), compound multi-step fallback, privacy
//!    blanking fail-closed, and `VisionRing` frame-drift fail-closed.

#![forbid(unsafe_code)]

const COMMIT_WORDS: &[&str] = &[
    "send", "delete", "remove", "erase", "trash", "discard", "buy", "pay",
    "purchase", "checkout", "submit", "publish", "post", "confirm", "transfer",
    "wire", "approve", "overwrite", "empty", "unsubscribe",
];

const CORRECTION_CUES: &[&str] = &[
    "no wait", "wait no", "actually", "instead", "never mind", "scratch that",
];

const ACTION_VERBS: &[&str] = &["click ", "tap ", "press ", "select ", "open "];

const NEGATION_OR_CONDITIONAL_WORDS: &[&str] = &[
    "don't", "dont", "not", "never", "avoid", "without", "stop", "if", "when", "unless", "before",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafetyClass {
    Free,
    Undoable,
    Committing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiBoxCandidate {
    pub target_id: u32,
    pub label: String,
    pub cx: i32,
    pub cy: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreBoundTarget {
    pub target_id: u32,
    pub label: String,
    pub cx: i32,
    pub cy: i32,
    pub safety: SafetyClass,
    pub bound_ring_seq: u64,
    pub generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PartialBindOutcome {
    PreBoundReady(PreBoundTarget),
    NotBindable { reason: &'static str },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitLaunchDecision {
    LaunchFastPath {
        target_id: u32,
        cx: i32,
        cy: i32,
        label: String,
    },
    HoldForCountdown {
        target_id: u32,
        cx: i32,
        cy: i32,
        label: String,
        reason: &'static str,
    },
    FallbackToModel {
        reason: &'static str,
    },
}

fn split_words(s: &str) -> Vec<String> {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

fn has_commit_word(s: &str) -> bool {
    split_words(s)
        .iter()
        .any(|w| COMMIT_WORDS.contains(&w.as_str()))
}

fn active_tail_clause(partial: &str) -> String {
    let low = partial.trim().to_ascii_lowercase();
    let best_cut = CORRECTION_CUES
        .iter()
        .filter_map(|cue| low.rfind(cue).map(|p| p + cue.len()))
        .max()
        .unwrap_or(0);
    low[best_cut..].trim().to_owned()
}

fn has_negation_or_conditional(clause: &str) -> bool {
    clause
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '\'')
        .any(|w| !w.is_empty() && NEGATION_OR_CONDITIONAL_WORDS.contains(&w))
}

fn extract_target_phrase(clause: &str) -> Option<(String, bool)> {
    let mut best: Option<(usize, &str)> = None;
    for v in ACTION_VERBS {
        if let Some(pos) = clause.rfind(v) {
            if best.is_none_or(|(bp, _)| pos >= bp) {
                best = Some((pos, *v));
            }
        }
    }
    let (pos, verb) = best?;
    let rest = clause[pos + verb.len()..].trim();
    let words: Vec<String> = split_words(rest)
        .into_iter()
        .filter(|w| {
            !matches!(
                w.as_str(),
                "the" | "a" | "an" | "on" | "button" | "icon" | "please"
            )
        })
        .take(3)
        .collect();
    if words.is_empty() {
        return None;
    }
    let compound = clause.contains(" and ") || clause.contains(" then ");
    Some((words.join(" "), compound))
}

fn word_boundary_sim(target: &str, cand: &str) -> f64 {
    let tw = split_words(target);
    let cw = split_words(cand);
    if tw.is_empty() || cw.is_empty() {
        return 0.0;
    }
    if tw == cw {
        return 1.0;
    }
    let hits = tw.iter().filter(|w| cw.contains(w)).count();
    if hits == 0 {
        return 0.0;
    }
    if hits == tw.len() || hits == cw.len() {
        let ratio = (tw.len().min(cw.len()) as f64) / (tw.len().max(cw.len()) as f64);
        return (0.65 + 0.25 * ratio).clamp(0.0, 0.90);
    }
    (hits as f64 / tw.len().max(cw.len()) as f64).clamp(0.0, 0.70)
}

#[derive(Default)]
pub struct LivePartialTargetBinder {
    generation: u64,
    bound: Option<PreBoundTarget>,
}

impl LivePartialTargetBinder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.bound = None;
    }

    pub fn current_bound(&self) -> Option<&PreBoundTarget> {
        self.bound.as_ref()
    }

    pub fn on_partial_transcript(
        &mut self,
        partial: &str,
        candidates: &[UiBoxCandidate],
        ring_seq: u64,
        privacy_blanked: bool,
    ) -> PartialBindOutcome {
        self.generation = self.generation.saturating_add(1);
        self.bound = None;
        if privacy_blanked {
            return PartialBindOutcome::NotBindable {
                reason: "privacy_blanked",
            };
        }
        let tail = active_tail_clause(partial);
        if has_negation_or_conditional(&tail) {
            return PartialBindOutcome::NotBindable {
                reason: "negated_or_conditional_utterance",
            };
        }
        let Some((phrase, is_compound)) = extract_target_phrase(&tail) else {
            return PartialBindOutcome::NotBindable {
                reason: "no_action_target_yet",
            };
        };
        if is_compound {
            return PartialBindOutcome::NotBindable {
                reason: "compound_multi_step_utterance",
            };
        }

        let mut scored: Vec<(f64, &UiBoxCandidate)> = candidates
            .iter()
            .filter_map(|c| {
                let s = word_boundary_sim(&phrase, &c.label);
                (s >= 0.78).then_some((s, c))
            })
            .collect();
        if scored.is_empty() {
            return PartialBindOutcome::NotBindable {
                reason: "no_unambiguous_candidate",
            };
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        let (best_s, best_c) = scored[0];
        let second_s = scored.get(1).map_or(0.0, |x| x.0);
        if scored.len() > 1 && (best_s - second_s) < 0.25 {
            return PartialBindOutcome::NotBindable {
                reason: "ambiguous_twin_candidates",
            };
        }

        let safety = if has_commit_word(&tail) || has_commit_word(&best_c.label) {
            SafetyClass::Committing
        } else {
            SafetyClass::Undoable
        };
        let target = PreBoundTarget {
            target_id: best_c.target_id,
            label: best_c.label.clone(),
            cx: best_c.cx,
            cy: best_c.cy,
            safety,
            bound_ring_seq: ring_seq,
            generation: self.generation,
        };
        self.bound = Some(target.clone());
        PartialBindOutcome::PreBoundReady(target)
    }

    /// Evaluates endpointing commit (`is_final == true`). Re-checks live frame drift,
    /// privacy, final-clause match, negation/conditional cues, and `Committing` lock.
    pub fn on_commit_endpoint(
        &mut self,
        final_text: &str,
        live_ring_seq: u64,
        max_frame_drift: u64,
        privacy_blanked: bool,
    ) -> CommitLaunchDecision {
        let Some(b) = self.bound.take() else {
            return CommitLaunchDecision::FallbackToModel {
                reason: "nothing_prebound",
            };
        };
        if privacy_blanked {
            return CommitLaunchDecision::FallbackToModel {
                reason: "privacy_blanked",
            };
        }
        if live_ring_seq < b.bound_ring_seq || live_ring_seq - b.bound_ring_seq > max_frame_drift {
            return CommitLaunchDecision::FallbackToModel {
                reason: "screen_drifted_before_commit",
            };
        }
        let tail = active_tail_clause(final_text);
        if has_negation_or_conditional(&tail) {
            return CommitLaunchDecision::FallbackToModel {
                reason: "negated_or_conditional_utterance",
            };
        }
        let Some((phrase, is_compound)) = extract_target_phrase(&tail) else {
            return CommitLaunchDecision::FallbackToModel {
                reason: "final_utterance_changed",
            };
        };
        if is_compound || word_boundary_sim(&phrase, &b.label) < 0.78 {
            return CommitLaunchDecision::FallbackToModel {
                reason: "final_target_diverged",
            };
        }

        if b.safety == SafetyClass::Committing || has_commit_word(&tail) {
            return CommitLaunchDecision::HoldForCountdown {
                target_id: b.target_id,
                cx: b.cx,
                cy: b.cy,
                label: b.label,
                reason: "committing_target_requires_countdown",
            };
        }

        CommitLaunchDecision::LaunchFastPath {
            target_id: b.target_id,
            cx: b.cx,
            cy: b.cy,
            label: b.label,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ui() -> Vec<UiBoxCandidate> {
        vec![
            UiBoxCandidate {
                target_id: 1,
                label: "Save Draft".into(),
                cx: 120,
                cy: 40,
            },
            UiBoxCandidate {
                target_id: 2,
                label: "Cancel".into(),
                cx: 220,
                cy: 40,
            },
            UiBoxCandidate {
                target_id: 3,
                label: "Send Email".into(),
                cx: 340,
                cy: 40,
            },
            UiBoxCandidate {
                target_id: 4,
                label: "Add".into(),
                cx: 100,
                cy: 200,
            },
            UiBoxCandidate {
                target_id: 5,
                label: "Add".into(),
                cx: 100,
                cy: 240,
            },
        ]
    }

    #[test]
    fn binds_during_speech_handles_self_correction_locks_committing_and_falls_back_on_drift_or_twins(
    ) {
        let ui = sample_ui();
        let mut binder = LivePartialTargetBinder::new();

        // 1) Self-correction mid-sentence binds post-correction Cancel.
        let p1 = binder.on_partial_transcript("click Save Draft, no wait, click Cancel", &ui, 100, false);
        assert!(matches!(
            p1,
            PartialBindOutcome::PreBoundReady(ref t)
            if t.target_id == 2 && t.safety == SafetyClass::Undoable
        ));
        assert_eq!(
            binder.on_commit_endpoint("click Save Draft, no wait, click Cancel.", 101, 1, false),
            CommitLaunchDecision::LaunchFastPath {
                target_id: 2,
                cx: 220,
                cy: 40,
                label: "Cancel".into(),
            }
        );

        // 2) Irreversible "click Send Email" pre-binds coordinates but strictly locks behind countdown.
        let p2 = binder.on_partial_transcript("click the Send Email button", &ui, 200, false);
        assert!(matches!(
            p2,
            PartialBindOutcome::PreBoundReady(ref t)
            if t.target_id == 3 && t.safety == SafetyClass::Committing
        ));
        assert!(matches!(
            binder.on_commit_endpoint("click the Send Email button", 200, 1, false),
            CommitLaunchDecision::HoldForCountdown {
                target_id: 3,
                reason: "committing_target_requires_countdown",
                ..
            }
        ));

        // 3) Ambiguous twin "Add" buttons fail closed.
        assert_eq!(
            binder.on_partial_transcript("click Add", &ui, 300, false),
            PartialBindOutcome::NotBindable {
                reason: "ambiguous_twin_candidates"
            }
        );

        // 4) Screen drift between partial bind and commit falls back safely.
        let _ = binder.on_partial_transcript("click Cancel", &ui, 400, false);
        assert_eq!(
            binder.on_commit_endpoint("click Cancel", 410, 1, false),
            CommitLaunchDecision::FallbackToModel {
                reason: "screen_drifted_before_commit"
            }
        );

        // 5) Compound utterance stays with planner.
        assert_eq!(
            binder.on_partial_transcript("click Cancel and open Safari", &ui, 500, false),
            PartialBindOutcome::NotBindable {
                reason: "compound_multi_step_utterance"
            }
        );

        // 6) Negation, conditional, and privacy blanking fail closed on both partial and commit.
        assert_eq!(
            binder.on_partial_transcript("don't click Cancel", &ui, 600, false),
            PartialBindOutcome::NotBindable {
                reason: "negated_or_conditional_utterance"
            }
        );
        assert_eq!(
            binder.on_partial_transcript("if a popup shows, click Cancel", &ui, 601, false),
            PartialBindOutcome::NotBindable {
                reason: "negated_or_conditional_utterance"
            }
        );
        let _ = binder.on_partial_transcript("click Cancel", &ui, 700, false);
        assert_eq!(
            binder.on_commit_endpoint("click Cancel", 700, 1, true),
            CommitLaunchDecision::FallbackToModel {
                reason: "privacy_blanked"
            }
        );
    }
}
