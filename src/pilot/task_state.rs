//! Deterministic task state machine, DAG plan validator, and evidence-gated
//! completion assessor (NOCA Pattern #1).
//!
//! Enforces strict lifecycle transitions (`Planning` -> `Running` ->
//! `AwaitingInput`/`Interrupted`/`Succeeded`/`Failed`/`Stopped`) and blocks
//! `Succeeded` unless every required plan step and deterministic tool receipt
//! check passes.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskStatus {
    Planning,
    Running,
    AwaitingInput,
    Interrupted,
    Succeeded,
    Failed,
    Stopped,
}

impl TaskStatus {
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Stopped)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanStep {
    pub id: String,
    pub title: String,
    pub depends_on: Vec<String>,
    pub requires_mutation: bool,
    pub completed: bool,
    pub receipt: Option<String>,
}

impl PlanStep {
    pub fn new(id: impl Into<String>, title: impl Into<String>, requires_mutation: bool) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            depends_on: Vec::new(),
            requires_mutation,
            completed: false,
            receipt: None,
        }
    }

    pub fn with_deps(mut self, deps: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.depends_on = deps.into_iter().map(Into::into).collect();
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssessorVerdict {
    Approved,
    Blocked(&'static str),
}

impl AssessorVerdict {
    pub fn reason(self) -> Option<&'static str> {
        match self {
            Self::Approved => None,
            Self::Blocked(why) => Some(why),
        }
    }
}

/// Validates a plan DAG (unique non-empty step IDs, every dependency exists,
/// zero self-loops, zero cycles) via Kahn's topological sort and returns a
/// deterministic execution order.
pub fn validate_plan_dag(steps: &[PlanStep]) -> Result<Vec<String>, String> {
    let mut ids = BTreeSet::new();
    for step in steps {
        if step.id.trim().is_empty() {
            return Err("plan step id must not be empty".into());
        }
        if !ids.insert(step.id.clone()) {
            return Err(format!("duplicate plan step id: {}", step.id));
        }
    }
    let mut indegree: BTreeMap<String, usize> = ids.iter().map(|id| (id.clone(), 0)).collect();
    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for step in steps {
        for dep in &step.depends_on {
            if dep == &step.id {
                return Err(format!("self-dependency in plan step: {}", step.id));
            }
            if !ids.contains(dep) {
                return Err(format!("missing dependency '{dep}' referenced by step '{}'", step.id));
            }
            *indegree.entry(step.id.clone()).or_insert(0) += 1;
            adj.entry(dep.clone()).or_default().push(step.id.clone());
        }
    }
    let mut ready: VecDeque<String> = indegree
        .iter()
        .filter_map(|(id, &deg)| (deg == 0).then(|| id.clone()))
        .collect();
    let mut order = Vec::with_capacity(steps.len());
    while let Some(node) = ready.pop_front() {
        order.push(node.clone());
        if let Some(children) = adj.get(&node) {
            for child in children {
                if let Some(deg) = indegree.get_mut(child) {
                    *deg -= 1;
                    if *deg == 0 {
                        ready.push_back(child.clone());
                    }
                }
            }
        }
    }
    if order.len() != steps.len() {
        return Err("plan DAG contains a dependency cycle".into());
    }
    Ok(order)
}

#[derive(Clone, Debug)]
pub struct TaskMachine {
    status: TaskStatus,
    steps: Vec<PlanStep>,
}

impl Default for TaskMachine {
    fn default() -> Self {
        Self {
            status: TaskStatus::Planning,
            steps: Vec::new(),
        }
    }
}

impl TaskMachine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn running() -> Self {
        Self {
            status: TaskStatus::Running,
            steps: Vec::new(),
        }
    }

    pub fn status(&self) -> TaskStatus {
        self.status
    }

    pub fn steps(&self) -> &[PlanStep] {
        &self.steps
    }

    pub fn set_plan(&mut self, steps: Vec<PlanStep>) -> Result<Vec<String>, String> {
        let order = validate_plan_dag(&steps)?;
        self.steps = steps;
        Ok(order)
    }

    pub fn transition(&mut self, next: TaskStatus) -> Result<(), &'static str> {
        let allowed = match (self.status, next) {
            (a, b) if a == b => true,
            (TaskStatus::Planning, TaskStatus::Running | TaskStatus::Failed | TaskStatus::Stopped) => true,
            (
                TaskStatus::Running,
                TaskStatus::AwaitingInput
                | TaskStatus::Interrupted
                | TaskStatus::Succeeded
                | TaskStatus::Failed
                | TaskStatus::Stopped,
            ) => true,
            (
                TaskStatus::AwaitingInput,
                TaskStatus::Running | TaskStatus::Interrupted | TaskStatus::Failed | TaskStatus::Stopped,
            ) => true,
            (
                TaskStatus::Interrupted,
                TaskStatus::Running | TaskStatus::Failed | TaskStatus::Stopped,
            ) => true,
            _ => false,
        };
        if !allowed {
            return Err("invalid task state transition");
        }
        self.status = next;
        Ok(())
    }

    /// Records a deterministic tool receipt against a named plan step once all
    /// of its DAG dependencies have completed.
    pub fn complete_step(&mut self, step_id: &str, receipt: impl Into<String>) -> Result<(), &'static str> {
        if self.status != TaskStatus::Running {
            return Err("cannot complete plan step while task is not running");
        }
        let receipt = receipt.into();
        if receipt.trim().is_empty() {
            return Err("step completion requires a non-empty deterministic receipt");
        }
        let idx = self
            .steps
            .iter()
            .position(|s| s.id == step_id)
            .ok_or("unknown plan step id")?;
        let deps = self.steps[idx].depends_on.clone();
        for dep in deps {
            let dep_done = self
                .steps
                .iter()
                .find(|s| s.id == dep)
                .is_some_and(|s| s.completed && s.receipt.is_some());
            if !dep_done {
                return Err("cannot complete plan step before its dependencies");
            }
        }
        self.steps[idx].completed = true;
        self.steps[idx].receipt = Some(receipt);
        Ok(())
    }

    /// Deterministic Assessor Gate: blocks `Succeeded` unless the task is
    /// `Running`, `outcome_problem` is `None`, all plan steps have non-empty
    /// receipts, and any required mutation is backed by `"changed"` evidence.
    pub fn assess_and_complete(
        &mut self,
        evidence_kind: &str,
        action_required: bool,
        outcome_problem: Option<&'static str>,
    ) -> AssessorVerdict {
        if self.status != TaskStatus::Running {
            return AssessorVerdict::Blocked("Task is not in Running state; cannot mark Succeeded.");
        }
        if let Some(problem) = outcome_problem {
            let _ = self.transition(TaskStatus::Failed);
            return AssessorVerdict::Blocked(problem);
        }
        for step in &self.steps {
            if !step.completed || step.receipt.as_deref().is_none_or(|r| r.trim().is_empty()) {
                let _ = self.transition(TaskStatus::Failed);
                return AssessorVerdict::Blocked("A required plan step is missing its verification receipt.");
            }
            if step.requires_mutation && evidence_kind != "changed" {
                let _ = self.transition(TaskStatus::Failed);
                return AssessorVerdict::Blocked("A mutating plan step lacks verified state-change evidence.");
            }
        }
        if action_required && evidence_kind == "answer" {
            let _ = self.transition(TaskStatus::Failed);
            return AssessorVerdict::Blocked("Action requested, but only an unverified answer was produced.");
        }
        let _ = self.transition(TaskStatus::Succeeded);
        AssessorVerdict::Approved
    }

    /// Extended Assessor Gate (`AF-10`): inspects a finished deliverable artifact
    /// (`.docx`, `.xlsx`, `.md`, `.obj`, etc.) via `artifact_assessor` BEFORE
    /// allowing `TaskStatus::Succeeded`.
    pub fn assess_with_artifact(
        &mut self,
        evidence_kind: &str,
        action_required: bool,
        outcome_problem: Option<&'static str>,
        artifact_path: Option<&std::path::Path>,
        required_sections: &[&str],
    ) -> AssessorVerdict {
        if let Some(path) = artifact_path {
            if let super::artifact_assessor::ArtifactVerdict::Blocked { .. } =
                super::artifact_assessor::assess_artifact_path(path, required_sections)
            {
                let _ = self.transition(TaskStatus::Failed);
                return AssessorVerdict::Blocked(
                    "Finished deliverable failed independent artifact audit (placeholders, formula errors, or invalid geometry).",
                );
            }
        }
        self.assess_and_complete(evidence_kind, action_required, outcome_problem)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dag_validator_accepts_valid_plan_and_rejects_cycles_and_missing_deps() {
        let valid = vec![
            PlanStep::new("s1", "Open Notes", true),
            PlanStep::new("s2", "Type summary", true).with_deps(["s1"]),
            PlanStep::new("s3", "Verify title", false).with_deps(["s2"]),
        ];
        let order = validate_plan_dag(&valid).unwrap();
        assert_eq!(order, vec!["s1", "s2", "s3"]);

        let cycle = vec![
            PlanStep::new("a", "Step A", false).with_deps(["b"]),
            PlanStep::new("b", "Step B", false).with_deps(["a"]),
        ];
        assert!(validate_plan_dag(&cycle).unwrap_err().contains("cycle"));

        let missing = vec![PlanStep::new("a", "Step A", false).with_deps(["ghost"])];
        assert!(validate_plan_dag(&missing).unwrap_err().contains("missing dependency"));

        let self_loop = vec![PlanStep::new("a", "Self", false).with_deps(["a"])];
        assert!(validate_plan_dag(&self_loop).unwrap_err().contains("self-dependency"));
    }

    #[test]
    fn state_machine_blocks_fake_succeeded_without_receipts_and_enforces_transitions() {
        let mut m = TaskMachine::new();
        // Cannot jump straight from Planning -> Succeeded!
        assert!(m.transition(TaskStatus::Succeeded).is_err());
        assert_eq!(
            m.assess_and_complete("changed", false, None),
            AssessorVerdict::Blocked("Task is not in Running state; cannot mark Succeeded.")
        );

        m.set_plan(vec![
            PlanStep::new("open", "Open Notes", true),
            PlanStep::new("save", "Save Note", true).with_deps(["open"]),
        ])
        .unwrap();
        m.transition(TaskStatus::Running).unwrap();

        // Out-of-order dependency completion blocked.
        assert!(m.complete_step("save", "saved").is_err());
        // Empty receipt blocked.
        assert!(m.complete_step("open", "   ").is_err());

        // Missing step receipts block Succeeded.
        m.complete_step("open", "Notes frontmost pid=42").unwrap();
        let blocked = m.assess_and_complete("changed", true, None);
        assert!(matches!(blocked, AssessorVerdict::Blocked(_)));
        assert_eq!(m.status(), TaskStatus::Failed);

        // Fresh run with all receipts + verified change passes!
        let mut ok = TaskMachine::new();
        ok.set_plan(vec![
            PlanStep::new("open", "Open Notes", true),
            PlanStep::new("save", "Save Note", true).with_deps(["open"]),
        ])
        .unwrap();
        ok.transition(TaskStatus::Running).unwrap();
        ok.transition(TaskStatus::AwaitingInput).unwrap();
        ok.transition(TaskStatus::Running).unwrap();
        ok.complete_step("open", "Notes pid=42").unwrap();
        ok.complete_step("save", "file written 512B").unwrap();
        assert_eq!(ok.assess_and_complete("changed", true, None), AssessorVerdict::Approved);
        assert_eq!(ok.status(), TaskStatus::Succeeded);
        assert!(ok.status().is_terminal());
        assert!(ok.transition(TaskStatus::Running).is_err());
    }

    #[test]
    fn assess_with_artifact_blocks_todo_report_and_approves_clean_report() {
        let td = std::env::temp_dir().join(format!("wmcp-task-art-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();

        let dirty = td.join("dirty.md");
        std::fs::write(&dirty, "# Report\nSummary\nTODO finish numbers\n").unwrap();
        let mut m1 = TaskMachine::running();
        m1.set_plan(vec![PlanStep::new("s1", "Write report", true)]).unwrap();
        m1.complete_step("s1", "saved dirty.md").unwrap();
        assert!(matches!(
            m1.assess_with_artifact("changed", true, None, Some(&dirty), &["Summary"]),
            AssessorVerdict::Blocked(_)
        ));
        assert_eq!(m1.status(), TaskStatus::Failed);

        let clean = td.join("clean.md");
        std::fs::write(&clean, "# Report\nSummary: Revenue grew 14%.\n").unwrap();
        let mut m2 = TaskMachine::running();
        m2.set_plan(vec![PlanStep::new("s1", "Write report", true)]).unwrap();
        m2.complete_step("s1", "saved clean.md").unwrap();
        assert_eq!(
            m2.assess_with_artifact("changed", true, None, Some(&clean), &["Summary"]),
            AssessorVerdict::Approved
        );
        assert_eq!(m2.status(), TaskStatus::Succeeded);
        let _ = std::fs::remove_dir_all(&td);
    }
}
