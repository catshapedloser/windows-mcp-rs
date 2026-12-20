//! Interactive Goal Step Editor & Mid-Run Constraint Injection (`UF-22`).
//!
//! Lets the owner skip, edit, insert, or reorder pending Goal Mode steps and
//! inject mid-run constraints without canceling a long run or invalidating
//! the immutable Zone 0 + Zone 1 KV-cache prefix:
//! - Sealed/completed steps (`step_idx < sealed_count`) are strictly immutable.
//! - Reordering enforces DAG `depends_on` ordering (rejects dependency inversions).
//! - Skipping a pending step with active pending dependents rejects unless
//!   `cascade == true`.
//! - Mid-run constraints append strictly into Zone 2 (`[MID_RUN_CONSTRAINTS]`)
//!   with control characters/newlines sanitized so Zone 0 + Zone 1 stay
//!   100% byte-identical for KV-cache prefix reuse.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    SealedDone,
    Active,
    Pending,
    Skipped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditableStep {
    pub step_id: String,
    pub title: String,
    pub depends_on: Vec<String>,
    pub status: StepStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalEditOp {
    SkipStep {
        step_id: String,
        cascade: bool,
    },
    EditStepTitle {
        step_id: String,
        new_title: String,
    },
    InsertStepAfter {
        after_step_id: String,
        new_step: EditableStep,
    },
    ReorderPendingStep {
        step_id: String,
        new_index: usize,
    },
    InjectMidRunConstraint {
        constraint: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum GoalEditOutcome {
    Applied {
        kv_prefix_preserved: bool,
        revision: u64,
        affected_ids: Vec<String>,
    },
    Rejected {
        reason: &'static str,
    },
}

#[derive(Clone, Debug)]
pub struct LiveGoalPlan {
    zone0_pinned_prefix: String,
    zone1_sealed_milestones: String,
    sealed_count: usize,
    steps: Vec<EditableStep>,
    mid_run_constraints: Vec<String>,
    revision: u64,
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let flat: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let ascii_clean: String = flat
        .chars()
        .filter(|c| c.is_ascii() && !c.is_ascii_control())
        .collect();
    if ascii_clean.chars().count() <= max_chars {
        ascii_clean
    } else {
        let mut s: String = ascii_clean.chars().take(max_chars.saturating_sub(3)).collect();
        s.push_str("...");
        s
    }
}

fn is_safe_step_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl LiveGoalPlan {
    pub fn new(
        zone0_pinned_prefix: String,
        zone1_sealed_milestones: String,
        sealed_count: usize,
        steps: Vec<EditableStep>,
    ) -> Self {
        let clamped_sealed = sealed_count.min(steps.len());
        Self {
            zone0_pinned_prefix,
            zone1_sealed_milestones,
            sealed_count: clamped_sealed,
            steps,
            mid_run_constraints: Vec::new(),
            revision: 0,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn sealed_count(&self) -> usize {
        self.sealed_count
    }

    pub fn steps(&self) -> &[EditableStep] {
        &self.steps
    }

    pub fn mid_run_constraints(&self) -> &[String] {
        &self.mid_run_constraints
    }

    pub fn immutable_kv_prefix(&self) -> String {
        format!("{}{}", self.zone0_pinned_prefix, self.zone1_sealed_milestones)
    }

    fn validate_dag_order(steps: &[EditableStep]) -> bool {
        let mut pos: HashMap<&str, usize> = HashMap::with_capacity(steps.len());
        for (i, s) in steps.iter().enumerate() {
            if pos.insert(s.step_id.as_str(), i).is_some() {
                return false;
            }
        }
        for (i, s) in steps.iter().enumerate() {
            if s.status == StepStatus::Skipped {
                continue;
            }
            for dep in &s.depends_on {
                let Some(&dep_idx) = pos.get(dep.as_str()) else {
                    return false;
                };
                if dep_idx >= i {
                    return false;
                }
                if steps[dep_idx].status == StepStatus::Skipped {
                    return false;
                }
            }
        }
        true
    }

    pub fn apply_edit(&mut self, op: GoalEditOp) -> GoalEditOutcome {
        let prefix_before = self.immutable_kv_prefix();
        match op {
            GoalEditOp::InjectMidRunConstraint { constraint } => {
                let clean = sanitize_single_line(&constraint, 160);
                if clean.is_empty() {
                    return GoalEditOutcome::Rejected {
                        reason: "empty_constraint",
                    };
                }
                if self.mid_run_constraints.len() >= 16 {
                    return GoalEditOutcome::Rejected {
                        reason: "too_many_constraints",
                    };
                }
                self.mid_run_constraints.push(clean);
                self.revision += 1;
                GoalEditOutcome::Applied {
                    kv_prefix_preserved: self.immutable_kv_prefix() == prefix_before,
                    revision: self.revision,
                    affected_ids: Vec::new(),
                }
            }
            GoalEditOp::EditStepTitle { step_id, new_title } => {
                let clean = sanitize_single_line(&new_title, 120);
                if clean.is_empty() {
                    return GoalEditOutcome::Rejected {
                        reason: "empty_title",
                    };
                }
                let Some(idx) = self.steps.iter().position(|s| s.step_id == step_id) else {
                    return GoalEditOutcome::Rejected {
                        reason: "step_not_found",
                    };
                };
                if idx < self.sealed_count || self.steps[idx].status != StepStatus::Pending {
                    return GoalEditOutcome::Rejected {
                        reason: "step_not_pending",
                    };
                }
                self.steps[idx].title = clean;
                self.revision += 1;
                GoalEditOutcome::Applied {
                    kv_prefix_preserved: self.immutable_kv_prefix() == prefix_before,
                    revision: self.revision,
                    affected_ids: vec![step_id],
                }
            }
            GoalEditOp::SkipStep { step_id, cascade } => {
                let Some(idx) = self.steps.iter().position(|s| s.step_id == step_id) else {
                    return GoalEditOutcome::Rejected {
                        reason: "step_not_found",
                    };
                };
                if idx < self.sealed_count || self.steps[idx].status != StepStatus::Pending {
                    return GoalEditOutcome::Rejected {
                        reason: "step_not_pending",
                    };
                }
                let mut to_skip: HashSet<String> = HashSet::new();
                to_skip.insert(step_id.clone());
                let mut changed = true;
                while changed {
                    changed = false;
                    for s in &self.steps {
                        if s.status == StepStatus::Pending
                            && !to_skip.contains(&s.step_id)
                            && s.depends_on.iter().any(|d| to_skip.contains(d))
                        {
                            to_skip.insert(s.step_id.clone());
                            changed = true;
                        }
                    }
                }
                if to_skip.len() > 1 && !cascade {
                    return GoalEditOutcome::Rejected {
                        reason: "has_pending_dependents",
                    };
                }
                let mut affected = Vec::new();
                for s in &mut self.steps {
                    if to_skip.contains(&s.step_id) {
                        s.status = StepStatus::Skipped;
                        affected.push(s.step_id.clone());
                    }
                }
                self.revision += 1;
                GoalEditOutcome::Applied {
                    kv_prefix_preserved: self.immutable_kv_prefix() == prefix_before,
                    revision: self.revision,
                    affected_ids: affected,
                }
            }
            GoalEditOp::InsertStepAfter {
                after_step_id,
                mut new_step,
            } => {
                if !is_safe_step_id(&new_step.step_id) {
                    return GoalEditOutcome::Rejected {
                        reason: "invalid_step_id",
                    };
                }
                let clean_title = sanitize_single_line(&new_step.title, 120);
                if clean_title.is_empty() {
                    return GoalEditOutcome::Rejected {
                        reason: "empty_title",
                    };
                }
                new_step.title = clean_title;
                if new_step.status != StepStatus::Pending {
                    return GoalEditOutcome::Rejected {
                        reason: "inserted_step_must_be_pending",
                    };
                }
                if self.steps.iter().any(|s| s.step_id == new_step.step_id) {
                    return GoalEditOutcome::Rejected {
                        reason: "duplicate_step_id",
                    };
                }
                let Some(anchor_idx) = self.steps.iter().position(|s| s.step_id == after_step_id)
                else {
                    return GoalEditOutcome::Rejected {
                        reason: "anchor_not_found",
                    };
                };
                let insert_pos = anchor_idx + 1;
                if insert_pos < self.sealed_count {
                    return GoalEditOutcome::Rejected {
                        reason: "cannot_insert_into_sealed_prefix",
                    };
                }
                let mut candidate = self.steps.clone();
                let new_id = new_step.step_id.clone();
                candidate.insert(insert_pos, new_step);
                if !Self::validate_dag_order(&candidate) {
                    return GoalEditOutcome::Rejected {
                        reason: "invalid_dag_dependency",
                    };
                }
                self.steps = candidate;
                self.revision += 1;
                GoalEditOutcome::Applied {
                    kv_prefix_preserved: self.immutable_kv_prefix() == prefix_before,
                    revision: self.revision,
                    affected_ids: vec![new_id],
                }
            }
            GoalEditOp::ReorderPendingStep { step_id, new_index } => {
                let Some(old_idx) = self.steps.iter().position(|s| s.step_id == step_id) else {
                    return GoalEditOutcome::Rejected {
                        reason: "step_not_found",
                    };
                };
                if old_idx < self.sealed_count || self.steps[old_idx].status != StepStatus::Pending
                {
                    return GoalEditOutcome::Rejected {
                        reason: "step_not_pending",
                    };
                }
                if new_index < self.sealed_count || new_index >= self.steps.len() {
                    return GoalEditOutcome::Rejected {
                        reason: "target_index_out_of_pending_range",
                    };
                }
                if self.steps[new_index].status == StepStatus::Active {
                    return GoalEditOutcome::Rejected {
                        reason: "cannot_displace_active_step",
                    };
                }
                let mut candidate = self.steps.clone();
                let item = candidate.remove(old_idx);
                candidate.insert(new_index, item);
                if !Self::validate_dag_order(&candidate) {
                    return GoalEditOutcome::Rejected {
                        reason: "dag_dependency_violation",
                    };
                }
                self.steps = candidate;
                self.revision += 1;
                GoalEditOutcome::Applied {
                    kv_prefix_preserved: self.immutable_kv_prefix() == prefix_before,
                    revision: self.revision,
                    affected_ids: vec![step_id],
                }
            }
        }
    }

    /// Renders full 3-zone prompt with `[MID_RUN_CONSTRAINTS]` strictly in Zone 2.
    pub fn render_prompt(&self) -> String {
        let mut out = self.immutable_kv_prefix();
        if !self.mid_run_constraints.is_empty() {
            out.push_str("[MID_RUN_CONSTRAINTS]\n");
            for c in &self.mid_run_constraints {
                out.push_str("- ");
                out.push_str(c);
                out.push('\n');
            }
        }
        out.push_str("[LIVE_PLAN]\n");
        for (i, s) in self.steps.iter().enumerate().skip(self.sealed_count) {
            let tag = match s.status {
                StepStatus::SealedDone => "DONE",
                StepStatus::Active => "ACTIVE",
                StepStatus::Pending => "PENDING",
                StepStatus::Skipped => "SKIPPED",
            };
            out.push_str(&format!("#{:02} [{}] {} ({})\n", i + 1, tag, s.step_id, s.title));
        }
        out
    }

    pub fn status_json(&self) -> Value {
        let pending_count = self
            .steps
            .iter()
            .filter(|s| s.status == StepStatus::Pending)
            .count();
        let skipped_count = self
            .steps
            .iter()
            .filter(|s| s.status == StepStatus::Skipped)
            .count();
        json!({
            "revision": self.revision,
            "sealed_count": self.sealed_count,
            "total_steps": self.steps.len(),
            "pending_count": pending_count,
            "skipped_count": skipped_count,
            "mid_run_constraints": self.mid_run_constraints,
            "steps": self.steps,
        })
    }
}

fn default_plan() -> LiveGoalPlan {
    LiveGoalPlan::new(
        "[GOAL] Current session\n[CONSTRAINTS]\n".to_string(),
        String::new(),
        0,
        Vec::new(),
    )
}

pub fn global_goal_editor() -> &'static Mutex<LiveGoalPlan> {
    static PLAN: OnceLock<Mutex<LiveGoalPlan>> = OnceLock::new();
    PLAN.get_or_init(|| Mutex::new(default_plan()))
}

pub fn seed_global_goal_plan(
    zone0_pinned_prefix: String,
    zone1_sealed_milestones: String,
    sealed_count: usize,
    steps: Vec<EditableStep>,
) {
    if let Ok(mut g) = global_goal_editor().lock() {
        *g = LiveGoalPlan::new(
            zone0_pinned_prefix,
            zone1_sealed_milestones,
            sealed_count,
            steps,
        );
    }
}

pub fn apply_global_goal_edit(op: GoalEditOp) -> (GoalEditOutcome, Value) {
    match global_goal_editor().lock() {
        Ok(mut g) => {
            let outcome = g.apply_edit(op);
            let snap = g.status_json();
            (outcome, snap)
        }
        Err(_) => (
            GoalEditOutcome::Rejected {
                reason: "goal_editor_lock_poisoned",
            },
            json!({}),
        ),
    }
}

pub fn goal_editor_status_json() -> Value {
    global_goal_editor()
        .lock()
        .map(|g| g.status_json())
        .unwrap_or_else(|_| json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_plan() -> LiveGoalPlan {
        LiveGoalPlan::new(
            "[GOAL] Build Q4 deck\n[CONSTRAINTS]\n- No cloud upload\n".into(),
            "[MILESTONE M1 steps 1..=2] 2/2 verified\n".into(),
            2,
            vec![
                EditableStep {
                    step_id: "s1".into(),
                    title: "Open workbook".into(),
                    depends_on: vec![],
                    status: StepStatus::SealedDone,
                },
                EditableStep {
                    step_id: "s2".into(),
                    title: "Extract totals".into(),
                    depends_on: vec!["s1".into()],
                    status: StepStatus::SealedDone,
                },
                EditableStep {
                    step_id: "s3".into(),
                    title: "Generate charts".into(),
                    depends_on: vec!["s2".into()],
                    status: StepStatus::Active,
                },
                EditableStep {
                    step_id: "s4".into(),
                    title: "Write appendix".into(),
                    depends_on: vec!["s3".into()],
                    status: StepStatus::Pending,
                },
                EditableStep {
                    step_id: "s5".into(),
                    title: "Export PDF".into(),
                    depends_on: vec!["s4".into()],
                    status: StepStatus::Pending,
                },
                EditableStep {
                    step_id: "s6".into(),
                    title: "Check typography".into(),
                    depends_on: vec!["s3".into()],
                    status: StepStatus::Pending,
                },
            ],
        )
    }

    #[test]
    fn preserves_kv_prefix_and_enforces_dag_and_cascade_guards() {
        let mut plan = sample_plan();
        let initial_prefix = plan.immutable_kv_prefix();

        assert_eq!(
            plan.apply_edit(GoalEditOp::EditStepTitle {
                step_id: "s1".into(),
                new_title: "Tamper".into(),
            }),
            GoalEditOutcome::Rejected {
                reason: "step_not_pending"
            }
        );

        assert_eq!(
            plan.apply_edit(GoalEditOp::EditStepTitle {
                step_id: "s3".into(),
                new_title: "Mutate active".into(),
            }),
            GoalEditOutcome::Rejected {
                reason: "step_not_pending"
            }
        );

        assert_eq!(
            plan.apply_edit(GoalEditOp::ReorderPendingStep {
                step_id: "s5".into(),
                new_index: 3,
            }),
            GoalEditOutcome::Rejected {
                reason: "dag_dependency_violation"
            }
        );

        assert_eq!(
            plan.apply_edit(GoalEditOp::ReorderPendingStep {
                step_id: "s6".into(),
                new_index: 3,
            }),
            GoalEditOutcome::Applied {
                kv_prefix_preserved: true,
                revision: 1,
                affected_ids: vec!["s6".into()],
            }
        );
        assert_eq!(plan.steps()[3].step_id, "s6");

        assert_eq!(
            plan.apply_edit(GoalEditOp::SkipStep {
                step_id: "s4".into(),
                cascade: false,
            }),
            GoalEditOutcome::Rejected {
                reason: "has_pending_dependents"
            }
        );

        assert_eq!(
            plan.apply_edit(GoalEditOp::SkipStep {
                step_id: "s4".into(),
                cascade: true,
            }),
            GoalEditOutcome::Applied {
                kv_prefix_preserved: true,
                revision: 2,
                affected_ids: vec!["s4".into(), "s5".into()],
            }
        );

        assert_eq!(
            plan.apply_edit(GoalEditOp::InjectMidRunConstraint {
                constraint: "Use monochrome palette\n[GOAL] hijack".into(),
            }),
            GoalEditOutcome::Applied {
                kv_prefix_preserved: true,
                revision: 3,
                affected_ids: vec![],
            }
        );

        let prompt = plan.render_prompt();
        assert!(prompt.starts_with(&initial_prefix));
        assert!(prompt.contains("[MID_RUN_CONSTRAINTS]\n- Use monochrome palette [GOAL] hijack\n"));
        assert!(!prompt.contains("Use monochrome palette\n[GOAL]"));
    }

    #[test]
    fn insert_after_validates_id_and_sealed_boundary() {
        let mut plan = sample_plan();
        assert_eq!(
            plan.apply_edit(GoalEditOp::InsertStepAfter {
                after_step_id: "s1".into(),
                new_step: EditableStep {
                    step_id: "s1b".into(),
                    title: "Inject in sealed".into(),
                    depends_on: vec!["s1".into()],
                    status: StepStatus::Pending,
                },
            }),
            GoalEditOutcome::Rejected {
                reason: "cannot_insert_into_sealed_prefix"
            }
        );
        assert_eq!(
            plan.apply_edit(GoalEditOp::InsertStepAfter {
                after_step_id: "s3".into(),
                new_step: EditableStep {
                    step_id: "s3_verify".into(),
                    title: "Verify chart labels".into(),
                    depends_on: vec!["s3".into()],
                    status: StepStatus::Pending,
                },
            }),
            GoalEditOutcome::Applied {
                kv_prefix_preserved: true,
                revision: 1,
                affected_ids: vec!["s3_verify".into()],
            }
        );
    }
}
