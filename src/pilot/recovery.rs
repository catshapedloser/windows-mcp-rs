//! Structured Mid-Block Mistake-Recovery Planner & Self-Healing Ladder (`AF-23`).
//!
//! Plans deterministic, bounded mid-block self-repair before burning an LLM
//! recovery turn:
//! - Hard safety invariant: `SafetyClass::Committing` ALWAYS halts fail-closed
//!   (`IrreversibleDivergence -> HaltForUser`) across EVERY verb (Click, Type, Key).
//! - Prioritizes `FocusHijack` before `UnexpectedModal` so Pilot refocuses
//!   `expected_app` first and never sends `Escape` or `Cmd+Z` into a foreign app.
//! - Supports `ScrollIntoView` for off-screen targets, bounded `<= 2` taboo-free
//!   spiral probes on reversible no-effect clicks, and `A->B->A` oscillation escalation.

#![forbid(unsafe_code)]
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::collections::{HashMap, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafetyClass {
    Free,
    Undoable,
    Committing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FailedVerb {
    Click { target: Point, label: String },
    TypeText { field: String },
    KeyChord { chord: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureHint {
    NoEffect,
    SemanticContradiction,
    OffScreenOrOccluded,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepObservation {
    pub expected_app: String,
    pub actual_app: String,
    pub modal_appeared: bool,
    pub before_hash: u64,
    pub after_hash: u64,
    pub hint: FailureHint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MistakeKind {
    IrreversibleDivergence,
    OscillationLoop,
    FocusHijack,
    UnexpectedModal,
    OffScreenTarget,
    NoEffectClick,
    WrongTextTarget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepairStep {
    DismissModalEscape,
    RefocusApp(String),
    ScrollIntoView { target_label: String },
    RetryClickOffset { target: Point, dx: i32, dy: i32 },
    RetryOriginal,
    EscalateToModel { reason: &'static str },
    HaltForUser { reason: &'static str },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryPlan {
    pub mistake: MistakeKind,
    pub steps: Vec<RepairStep>,
    pub halted_for_user: bool,
    pub escalate_to_model: bool,
}

impl RecoveryPlan {
    pub fn to_hint_line(&self) -> String {
        format!(
            "[RecoveryHint: {:?} -> {:?} (halt={}, escalate={})]",
            self.mistake, self.steps, self.halted_for_user, self.escalate_to_model
        )
    }
}

pub struct MidBlockRecoveryPlanner {
    max_retries_per_sig: u8,
    offset_px: i32,
    taboo_radius_px: i32,
    retries: HashMap<String, u8>,
    taboo_points: Vec<(String, Point)>,
    recent_states: VecDeque<(String, u64, u64)>,
}

const SPIRAL_OFFSETS: &[(i32, i32)] = &[
    (1, 0),
    (-1, 0),
    (0, 1),
    (0, -1),
    (1, 1),
    (-1, -1),
    (1, -1),
    (-1, 1),
];

impl Default for MidBlockRecoveryPlanner {
    fn default() -> Self {
        Self::new(2)
    }
}

impl MidBlockRecoveryPlanner {
    pub fn new(max_retries_per_sig: u8) -> Self {
        Self {
            max_retries_per_sig: max_retries_per_sig.clamp(1, 3),
            offset_px: 8,
            taboo_radius_px: 4,
            retries: HashMap::new(),
            taboo_points: Vec::new(),
            recent_states: VecDeque::with_capacity(8),
        }
    }

    fn sig(app: &str, verb: &FailedVerb) -> String {
        match verb {
            FailedVerb::Click { target, label } => {
                format!("{app}:click:{label}:{},{}", target.x, target.y)
            }
            FailedVerb::TypeText { field } => format!("{app}:type:{field}"),
            FailedVerb::KeyChord { chord } => format!("{app}:key:{chord}"),
        }
    }

    fn is_taboo(&self, app: &str, pt: Point) -> bool {
        self.taboo_points.iter().any(|(a, p)| {
            a == app
                && (p.x - pt.x).abs() <= self.taboo_radius_px
                && (p.y - pt.y).abs() <= self.taboo_radius_px
        })
    }

    fn push_taboo(&mut self, app: &str, pt: Point) {
        if self.taboo_points.len() >= 64 {
            self.taboo_points.remove(0);
        }
        self.taboo_points.push((app.to_owned(), pt));
    }

    fn detects_oscillation(&self, sig: &str, before_h: u64, after_h: u64) -> bool {
        let repeats = self
            .recent_states
            .iter()
            .filter(|(s, bh, ah)| s == sig && *bh == before_h && *ah == after_h)
            .count();
        if repeats >= 2 {
            return true;
        }
        if let Some((_, prev_b, prev_a)) = self.recent_states.back() {
            if before_h != after_h && *prev_b == after_h && *prev_a == before_h {
                return true;
            }
        }
        false
    }

    pub fn plan_recovery(
        &mut self,
        verb: &FailedVerb,
        safety: SafetyClass,
        obs: &StepObservation,
    ) -> RecoveryPlan {
        // Hard safety invariant: NEVER auto-retry or probe ANY Committing action.
        if safety == SafetyClass::Committing {
            return RecoveryPlan {
                mistake: MistakeKind::IrreversibleDivergence,
                steps: vec![RepairStep::HaltForUser {
                    reason: "committing_action_unconfirmed_or_diverged",
                }],
                halted_for_user: true,
                escalate_to_model: false,
            };
        }

        let sig = Self::sig(&obs.expected_app, verb);
        let oscillating = self.detects_oscillation(&sig, obs.before_hash, obs.after_hash);
        if self.recent_states.len() >= 6 {
            self.recent_states.pop_front();
        }
        self.recent_states
            .push_back((sig.clone(), obs.before_hash, obs.after_hash));

        let count = self.retries.entry(sig).or_insert(0);
        *count = count.saturating_add(1);
        let attempt = *count;

        if oscillating || attempt > self.max_retries_per_sig {
            return RecoveryPlan {
                mistake: MistakeKind::OscillationLoop,
                steps: vec![RepairStep::EscalateToModel {
                    reason: if oscillating {
                        "oscillation_detected"
                    } else {
                        "retry_budget_exhausted"
                    },
                }],
                halted_for_user: false,
                escalate_to_model: true,
            };
        }

        // 1) Focus hijack takes priority over UnexpectedModal (never fire Escape into a foreign app).
        if !obs.expected_app.eq_ignore_ascii_case(&obs.actual_app) {
            return RecoveryPlan {
                mistake: MistakeKind::FocusHijack,
                steps: vec![
                    RepairStep::RefocusApp(obs.expected_app.clone()),
                    RepairStep::RetryOriginal,
                ],
                halted_for_user: false,
                escalate_to_model: false,
            };
        }

        // 2) Unexpected modal inside expected app on a reversible step -> Escape + retry.
        if obs.modal_appeared {
            return RecoveryPlan {
                mistake: MistakeKind::UnexpectedModal,
                steps: vec![RepairStep::DismissModalEscape, RepairStep::RetryOriginal],
                halted_for_user: false,
                escalate_to_model: false,
            };
        }

        // 3) Off-screen / occluded target -> ScrollIntoView + retry.
        if obs.hint == FailureHint::OffScreenOrOccluded {
            let label = match verb {
                FailedVerb::Click { label, .. } => label.clone(),
                FailedVerb::TypeText { field } => field.clone(),
                FailedVerb::KeyChord { chord } => chord.clone(),
            };
            return RecoveryPlan {
                mistake: MistakeKind::OffScreenTarget,
                steps: vec![
                    RepairStep::ScrollIntoView { target_label: label },
                    RepairStep::RetryOriginal,
                ],
                halted_for_user: false,
                escalate_to_model: false,
            };
        }

        // 4) Reversible no-effect click -> bounded taboo-free spiral offset probe.
        match verb {
            FailedVerb::Click { target, .. } => {
                self.push_taboo(&obs.expected_app, *target);
                let step = self.offset_px * i32::from(attempt);
                for &(ux, uy) in SPIRAL_OFFSETS {
                    let probe = Point {
                        x: target.x + ux * step,
                        y: target.y + uy * step,
                    };
                    if !self.is_taboo(&obs.expected_app, probe) {
                        self.push_taboo(&obs.expected_app, probe);
                        return RecoveryPlan {
                            mistake: MistakeKind::NoEffectClick,
                            steps: vec![RepairStep::RetryClickOffset {
                                target: *target,
                                dx: ux * step,
                                dy: uy * step,
                            }],
                            halted_for_user: false,
                            escalate_to_model: false,
                        };
                    }
                }
                RecoveryPlan {
                    mistake: MistakeKind::NoEffectClick,
                    steps: vec![RepairStep::EscalateToModel {
                        reason: "all_click_offsets_taboo",
                    }],
                    halted_for_user: false,
                    escalate_to_model: true,
                }
            }
            FailedVerb::TypeText { .. } => RecoveryPlan {
                mistake: MistakeKind::WrongTextTarget,
                steps: vec![RepairStep::EscalateToModel {
                    reason: "type_target_mismatch_needs_reaim",
                }],
                halted_for_user: false,
                escalate_to_model: true,
            },
            FailedVerb::KeyChord { .. } => RecoveryPlan {
                mistake: MistakeKind::NoEffectClick,
                steps: vec![RepairStep::EscalateToModel {
                    reason: "key_chord_no_effect",
                }],
                halted_for_user: false,
                escalate_to_model: true,
            },
        }
    }
}

/// Classifies a failed or unconfirmed action-block line from `moves.rs` into
/// `(FailedVerb, SafetyClass, FailureHint)` for structured mid-block recovery.
pub fn classify_move_failure(line: &str, why: &str) -> (FailedVerb, SafetyClass, FailureHint) {
    let trimmed = line.trim();
    let (raw_verb, rest) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
    let verb_low = raw_verb.trim_end_matches('?').to_ascii_lowercase();
    let rest_trim = rest.trim().trim_matches('"');

    let low_line = trimmed.to_ascii_lowercase();
    let is_read_only = matches!(
        verb_low.as_str(),
        "expect" | "wait" | "watch" | "zoom" | "in" | "when"
    );
    const COMMIT_WORDS: &[&str] = &[
        "send",
        "delete",
        "rm",
        "erase",
        "submit",
        "purchase",
        "pay",
        "transfer",
        "wire",
        "approve",
        "overwrite",
        "publish",
        "confirm",
    ];
    let is_commit = !is_read_only
        && low_line
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| !w.is_empty() && COMMIT_WORDS.contains(&w));
    let safety = if is_read_only {
        SafetyClass::Free
    } else if is_commit {
        SafetyClass::Committing
    } else {
        SafetyClass::Undoable
    };

    let verb = match verb_low.as_str() {
        "fill" | "type" => FailedVerb::TypeText {
            field: rest_trim.to_owned(),
        },
        "press" | "key" | "shortcut" => FailedVerb::KeyChord {
            chord: rest_trim.to_owned(),
        },
        _ => FailedVerb::Click {
            target: Point { x: 0, y: 0 },
            label: rest_trim.to_owned(),
        },
    };

    let low_why = why.to_ascii_lowercase();
    let hint = if low_why.contains("offscreen")
        || low_why.contains("off-screen")
        || low_why.contains("occluded")
        || low_why.contains("not visible")
    {
        FailureHint::OffScreenOrOccluded
    } else if low_why.contains("mismatch") || low_why.contains("contradict") {
        FailureHint::SemanticContradiction
    } else {
        FailureHint::NoEffect
    };

    (verb, safety, hint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_retries_committing_click_avoids_foreign_undo_and_recovers_focus_modal_scroll_and_loops()
    {
        let mut planner = MidBlockRecoveryPlanner::new(2);

        let send_click = FailedVerb::Click {
            target: Point { x: 420, y: 180 },
            label: "Send".into(),
        };
        let obs_modal = StepObservation {
            expected_app: "Mail".into(),
            actual_app: "Mail".into(),
            modal_appeared: true,
            before_hash: 1,
            after_hash: 2,
            hint: FailureHint::NoEffect,
        };
        let p_send = planner.plan_recovery(&send_click, SafetyClass::Committing, &obs_modal);
        assert_eq!(p_send.mistake, MistakeKind::IrreversibleDivergence);
        assert!(p_send.halted_for_user);
        assert!(!p_send.escalate_to_model);

        let type_v = FailedVerb::TypeText {
            field: "NotesBody".into(),
        };
        let obs_hijack = StepObservation {
            expected_app: "Notes".into(),
            actual_app: "Slack".into(),
            modal_appeared: true,
            before_hash: 10,
            after_hash: 20,
            hint: FailureHint::SemanticContradiction,
        };
        let p_hijack = planner.plan_recovery(&type_v, SafetyClass::Undoable, &obs_hijack);
        assert_eq!(p_hijack.mistake, MistakeKind::FocusHijack);
        assert_eq!(
            p_hijack.steps,
            vec![
                RepairStep::RefocusApp("Notes".into()),
                RepairStep::RetryOriginal
            ]
        );

        let btn = FailedVerb::Click {
            target: Point { x: 300, y: 880 },
            label: "Save Draft".into(),
        };
        let obs_off = StepObservation {
            expected_app: "Mail".into(),
            actual_app: "Mail".into(),
            modal_appeared: false,
            before_hash: 30,
            after_hash: 30,
            hint: FailureHint::OffScreenOrOccluded,
        };
        let p_scroll = planner.plan_recovery(&btn, SafetyClass::Undoable, &obs_off);
        assert_eq!(p_scroll.mistake, MistakeKind::OffScreenTarget);
        assert_eq!(
            p_scroll.steps,
            vec![
                RepairStep::ScrollIntoView {
                    target_label: "Save Draft".into()
                },
                RepairStep::RetryOriginal,
            ]
        );

        let tab = FailedVerb::Click {
            target: Point { x: 100, y: 100 },
            label: "Export".into(),
        };
        let obs_none = StepObservation {
            expected_app: "Blender".into(),
            actual_app: "Blender".into(),
            modal_appeared: false,
            before_hash: 50,
            after_hash: 51,
            hint: FailureHint::NoEffect,
        };
        let r1 = planner.plan_recovery(&tab, SafetyClass::Undoable, &obs_none);
        assert!(matches!(
            r1.steps[0],
            RepairStep::RetryClickOffset { dx: 8, dy: 0, .. }
        ));
        let obs_none2 = StepObservation {
            before_hash: 51,
            after_hash: 52,
            ..obs_none.clone()
        };
        let r2 = planner.plan_recovery(&tab, SafetyClass::Undoable, &obs_none2);
        assert!(matches!(
            r2.steps[0],
            RepairStep::RetryClickOffset { dx: 16, dy: 0, .. }
        ));
        let obs_none3 = StepObservation {
            before_hash: 52,
            after_hash: 53,
            ..obs_none
        };
        let r3 = planner.plan_recovery(&tab, SafetyClass::Undoable, &obs_none3);
        assert_eq!(r3.mistake, MistakeKind::OscillationLoop);
        assert!(r3.escalate_to_model);
    }

    #[test]
    fn detects_aba_state_oscillation_immediately() {
        let mut planner = MidBlockRecoveryPlanner::new(3);
        let tab = FailedVerb::Click {
            target: Point { x: 80, y: 80 },
            label: "Toggle".into(),
        };
        let ab = StepObservation {
            expected_app: "Safari".into(),
            actual_app: "Safari".into(),
            modal_appeared: false,
            before_hash: 0xAA,
            after_hash: 0xBB,
            hint: FailureHint::NoEffect,
        };
        let ba = StepObservation {
            before_hash: 0xBB,
            after_hash: 0xAA,
            ..ab.clone()
        };
        assert!(
            !planner
                .plan_recovery(&tab, SafetyClass::Undoable, &ab)
                .escalate_to_model
        );
        let osc = planner.plan_recovery(&tab, SafetyClass::Undoable, &ba);
        assert_eq!(osc.mistake, MistakeKind::OscillationLoop);
        assert!(osc.escalate_to_model);
    }

    #[test]
    fn word_boundary_commit_classification_catches_expanded_verbs_without_false_positives() {
        for commit_line in [
            "click \"Transfer\"",
            "click \"Wire Funds\"",
            "click \"Approve\"",
            "click \"Overwrite File\"",
            "click \"Erase Disk\"",
            "type rm -rf build",
        ] {
            let (_, safety, _) = classify_move_failure(commit_line, "no_effect");
            assert_eq!(safety, SafetyClass::Committing, "expected Committing for {commit_line}");
        }
        for safe_line in ["click \"Format\"", "click \"Reply to Sender\"", "expect \"Sent\""] {
            let (_, safety, _) = classify_move_failure(safe_line, "no_effect");
            assert_ne!(safety, SafetyClass::Committing, "unexpected Committing for {safe_line}");
        }
    }
}
