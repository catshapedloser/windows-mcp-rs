//! Semantic-Diff Deterministic Replay Self-Healer (`AF-31`).
//!
//! Rescues `0`-token `ReplayTrace` and `DistilledMacro` replays across minor UI updates
//! (shifted toolbar or `"Export PDF"` -> `"Export as PDF"`) while enforcing strict safety walls:
//! 1) Never auto-heals any `SafetyClass::Committing` step or any word-boundary `COMMIT_WORDS`
//!    label (both expected and candidate) -> returns `QuarantineCommittingDrift`.
//! 2) Requires exact canonical `role` match and finite coordinates (`f32::is_finite` NaN guard).
//! 3) Fuses word-boundary token Jaccard + neighbor landmark overlap + spatial proximity +
//!    optional 64-bit dHash Hamming bonus (`score >= 0.78`, `margin >= 0.22`).
//! 4) Hard per-run heal budget (`max_heals_per_run <= 2` default, clamped `1..=3`).

#![forbid(unsafe_code)]

const COMMIT_WORDS: &[&str] = &[
    "send", "delete", "remove", "erase", "trash", "discard", "buy", "pay",
    "purchase", "checkout", "submit", "publish", "post", "confirm", "transfer",
    "wire", "approve", "overwrite", "empty", "unsubscribe",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafetyClass {
    Free,
    Undoable,
    Committing,
}

#[derive(Clone, Debug)]
pub struct RecordedAnchor {
    pub role: String,
    pub label: String,
    pub neighbors: Vec<String>,
    pub norm_x: f32,
    pub norm_y: f32,
    pub dhash64: Option<u64>,
    pub safety: SafetyClass,
}

#[derive(Clone, Debug)]
pub struct LiveControl {
    pub id: u64,
    pub role: String,
    pub label: String,
    pub neighbors: Vec<String>,
    pub norm_x: f32,
    pub norm_y: f32,
    pub dhash64: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HealOutcome {
    Healed {
        matched_id: u64,
        matched_label: String,
        score: f32,
        margin: f32,
        heals_used: u8,
    },
    QuarantineCommittingDrift {
        reason: &'static str,
    },
    QuarantineAndEscalate {
        reason: &'static str,
    },
}

fn tokenize(s: &str) -> Vec<String> {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn has_commit_word(s: &str) -> bool {
    tokenize(s)
        .iter()
        .any(|w| COMMIT_WORDS.contains(&w.as_str()))
}

fn canonical_role(raw: &str) -> String {
    let low = raw.trim().to_ascii_lowercase();
    let stripped = low.strip_prefix("ax").unwrap_or(&low);
    match stripped {
        "button" | "btn" | "menuitem" => "button".into(),
        "textfield" | "textarea" | "searchfield" | "field" => "textfield".into(),
        "checkbox" | "chk" | "switch" => "checkbox".into(),
        "link" | "lnk" => "link".into(),
        other => other.to_owned(),
    }
}

fn token_jaccard(a: &[String], b: &[String]) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    let hits = a.iter().filter(|w| b.contains(w)).count();
    if hits == 0 {
        return 0.0;
    }
    let union = a.len() + b.len() - hits;
    (hits as f32) / (union.max(1) as f32)
}

fn neighbor_overlap(a: &[String], b: &[String]) -> f32 {
    let ta: Vec<String> = a.iter().flat_map(|s| tokenize(s)).collect();
    let tb: Vec<String> = b.iter().flat_map(|s| tokenize(s)).collect();
    token_jaccard(&ta, &tb)
}

pub struct ReplaySelfHealer {
    min_score: f32,
    min_margin: f32,
    max_heals_per_run: u8,
    heals_used: u8,
}

impl Default for ReplaySelfHealer {
    fn default() -> Self {
        Self::new(2)
    }
}

impl ReplaySelfHealer {
    pub fn new(max_heals_per_run: u8) -> Self {
        Self {
            min_score: 0.78,
            min_margin: 0.22,
            max_heals_per_run: max_heals_per_run.clamp(1, 3),
            heals_used: 0,
        }
    }

    pub fn heals_used(&self) -> u8 {
        self.heals_used
    }

    pub fn try_heal_step(
        &mut self,
        expected: &RecordedAnchor,
        live_controls: &[LiveControl],
    ) -> HealOutcome {
        if expected.safety == SafetyClass::Committing || has_commit_word(&expected.label) {
            return HealOutcome::QuarantineCommittingDrift {
                reason: "committing_target_drift_never_auto_heals",
            };
        }

        if self.heals_used >= self.max_heals_per_run {
            return HealOutcome::QuarantineAndEscalate {
                reason: "heal_budget_exhausted_layout_changed",
            };
        }

        if !expected.norm_x.is_finite() || !expected.norm_y.is_finite() {
            return HealOutcome::QuarantineAndEscalate {
                reason: "invalid_expected_coordinates",
            };
        }

        let want_role = canonical_role(&expected.role);
        let want_tokens = tokenize(&expected.label);
        let mut scored: Vec<(f32, &LiveControl)> = Vec::new();
        let mut in_place_committing_takeover = false;

        for ctrl in live_controls {
            if !ctrl.norm_x.is_finite()
                || !ctrl.norm_y.is_finite()
                || canonical_role(&ctrl.role) != want_role
            {
                continue;
            }
            let dist = (ctrl.norm_x - expected.norm_x).hypot(ctrl.norm_y - expected.norm_y);
            let nsim = neighbor_overlap(&expected.neighbors, &ctrl.neighbors);
            if has_commit_word(&ctrl.label) {
                if dist <= 0.12 || (dist <= 0.20 && nsim >= 0.50) {
                    in_place_committing_takeover = true;
                }
                continue;
            }
            let cand_tokens = tokenize(&ctrl.label);
            let lsim = token_jaccard(&want_tokens, &cand_tokens);
            let prox = (-dist * 3.5).exp();
            let dhash_bonus = match (expected.dhash64, ctrl.dhash64) {
                (Some(eh), Some(lh)) if (eh ^ lh).count_ones() <= 6 => 0.12,
                _ => 0.0,
            };
            let score = (0.52 * lsim + 0.24 * nsim + 0.24 * prox + dhash_bonus).clamp(0.0, 1.0);
            scored.push((score, ctrl));
        }

        if scored.is_empty() {
            if in_place_committing_takeover {
                return HealOutcome::QuarantineCommittingDrift {
                    reason: "undoable_target_replaced_by_committing_control",
                };
            }
            return HealOutcome::QuarantineAndEscalate {
                reason: "no_compatible_safe_candidate",
            };
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        let (best_s, best_c) = scored[0];
        let second_s = scored.get(1).map_or(0.0, |x| x.0);
        let margin = (best_s - second_s).max(0.0);

        if best_s >= self.min_score && (scored.len() == 1 || margin >= self.min_margin) {
            self.heals_used = self.heals_used.saturating_add(1);
            HealOutcome::Healed {
                matched_id: best_c.id,
                matched_label: best_c.label.clone(),
                score: best_s,
                margin,
                heals_used: self.heals_used,
            }
        } else if in_place_committing_takeover {
            HealOutcome::QuarantineCommittingDrift {
                reason: "undoable_target_replaced_by_committing_control",
            }
        } else if best_s >= self.min_score {
            HealOutcome::QuarantineAndEscalate {
                reason: "ambiguous_twin_candidates",
            }
        } else {
            HealOutcome::QuarantineAndEscalate {
                reason: "candidate_score_below_threshold",
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heals_shifted_renamed_undoable_button_blocks_committing_twins_nan_and_budget_overflow() {
        let mut healer = ReplaySelfHealer::new(2);

        let exp_undo = RecordedAnchor {
            role: "AXButton".into(),
            label: "Export PDF".into(),
            neighbors: vec!["Share".into(), "Print".into()],
            norm_x: 0.80,
            norm_y: 0.10,
            dhash64: Some(0xABCD_1234),
            safety: SafetyClass::Undoable,
        };
        let live = vec![
            LiveControl {
                id: 9,
                role: "AXButton".into(),
                label: "Export as PDF".into(),
                neighbors: vec!["Share".into()],
                norm_x: f32::NAN,
                norm_y: 0.10,
                dhash64: None,
            },
            LiveControl {
                id: 10,
                role: "AXButton".into(),
                label: "Export as PDF".into(),
                neighbors: vec!["Share".into(), "Print".into()],
                norm_x: 0.83,
                norm_y: 0.11,
                dhash64: Some(0xABCD_1235),
            },
            LiveControl {
                id: 11,
                role: "AXButton".into(),
                label: "Close".into(),
                neighbors: vec!["Minimize".into()],
                norm_x: 0.10,
                norm_y: 0.10,
                dhash64: Some(0x0000_FFFF),
            },
            LiveControl {
                id: 12,
                role: "AXButton".into(),
                label: "Delete Export".into(),
                neighbors: vec!["Share".into()],
                norm_x: 0.84,
                norm_y: 0.11,
                dhash64: None,
            },
        ];
        assert!(matches!(
            healer.try_heal_step(&exp_undo, &live),
            HealOutcome::Healed {
                matched_id: 10,
                heals_used: 1,
                ..
            }
        ));

        let exp_commit = RecordedAnchor {
            role: "AXButton".into(),
            label: "Send".into(),
            neighbors: vec!["Attach".into()],
            norm_x: 0.90,
            norm_y: 0.90,
            dhash64: None,
            safety: SafetyClass::Committing,
        };
        assert_eq!(
            healer.try_heal_step(&exp_commit, &live),
            HealOutcome::QuarantineCommittingDrift {
                reason: "committing_target_drift_never_auto_heals"
            }
        );

        let exp_add = RecordedAnchor {
            role: "AXButton".into(),
            label: "Add".into(),
            neighbors: vec!["Row".into()],
            norm_x: 0.50,
            norm_y: 0.50,
            dhash64: None,
            safety: SafetyClass::Undoable,
        };
        let twins = vec![
            LiveControl {
                id: 20,
                role: "AXButton".into(),
                label: "Add".into(),
                neighbors: vec!["Row".into()],
                norm_x: 0.50,
                norm_y: 0.49,
                dhash64: None,
            },
            LiveControl {
                id: 21,
                role: "AXButton".into(),
                label: "Add".into(),
                neighbors: vec!["Row".into()],
                norm_x: 0.50,
                norm_y: 0.51,
                dhash64: None,
            },
        ];
        assert_eq!(
            healer.try_heal_step(&exp_add, &twins),
            HealOutcome::QuarantineAndEscalate {
                reason: "ambiguous_twin_candidates"
            }
        );

        assert!(matches!(
            healer.try_heal_step(&exp_undo, &live),
            HealOutcome::Healed { heals_used: 2, .. }
        ));
        assert_eq!(
            healer.try_heal_step(&exp_undo, &live),
            HealOutcome::QuarantineAndEscalate {
                reason: "heal_budget_exhausted_layout_changed"
            }
        );
    }

    #[test]
    fn quarantines_committing_drift_when_undoable_target_replaced_in_place() {
        let mut healer = ReplaySelfHealer::new(2);
        let expected = RecordedAnchor {
            role: "AXButton".into(),
            label: "Export PDF".into(),
            neighbors: vec!["Share".into(), "Print".into()],
            norm_x: 0.80,
            norm_y: 0.10,
            dhash64: None,
            safety: SafetyClass::Undoable,
        };
        let live_replaced = vec![
            LiveControl {
                id: 30,
                role: "AXButton".into(),
                label: "Delete Draft".into(),
                neighbors: vec!["Share".into(), "Print".into()],
                norm_x: 0.80,
                norm_y: 0.11,
                dhash64: None,
            },
            LiveControl {
                id: 31,
                role: "AXButton".into(),
                label: "Settings".into(),
                neighbors: vec!["Help".into()],
                norm_x: 0.10,
                norm_y: 0.10,
                dhash64: None,
            },
        ];
        assert_eq!(
            healer.try_heal_step(&expected, &live_replaced),
            HealOutcome::QuarantineCommittingDrift {
                reason: "undoable_target_replaced_by_committing_control"
            }
        );
        assert_eq!(healer.heals_used(), 0);
    }
}
