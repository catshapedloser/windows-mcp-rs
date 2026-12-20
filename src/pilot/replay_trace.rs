//! Deterministic Action Replay Trace & Model-Free Lite Runner (NOCA #5 part 2).
//!
//! Exports verified `TaskMachine` receipts (`TaskStatus::Succeeded` only) as
//! `0600` JSONL replay traces, enabling model-free Lite mode repeats (`0` LLM
//! tokens) with strict fail-closed refusal on irreversible steps unless
//! explicitly authorized.

#![forbid(unsafe_code)]

use super::task_state::{TaskMachine, TaskStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TraceStep {
    pub seq: usize,
    pub step_id: String,
    pub tool: String,
    pub args: Value,
    pub receipt: String,
    pub irreversible: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReplayTrace {
    pub trace_id: String,
    pub goal: String,
    pub steps: Vec<TraceStep>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayReport {
    pub steps_replayed: usize,
    pub model_tokens_used: u64,
    pub halted_at: Option<(usize, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelfHealReplayReport {
    pub steps_replayed: usize,
    pub steps_healed: usize,
    pub model_tokens_used: u64,
    pub quarantined: bool,
    pub halted_at: Option<(usize, String)>,
}

impl ReplayTrace {
    /// Builds a deterministic replay trace strictly from a `Succeeded` `TaskMachine`
    /// where every plan step holds a verified non-empty receipt.
    pub fn from_verified_machine(
        trace_id: impl Into<String>,
        goal: impl Into<String>,
        machine: &TaskMachine,
        step_actions: &[(String, String, Value, bool)],
    ) -> Result<Self, &'static str> {
        if machine.status() != TaskStatus::Succeeded {
            return Err("cannot export replay trace from a non-succeeded task");
        }
        let mut steps = Vec::with_capacity(machine.steps().len());
        for (seq, plan_step) in machine.steps().iter().enumerate() {
            let Some(receipt) = plan_step.receipt.as_deref().filter(|r| !r.trim().is_empty()) else {
                return Err("cannot export replay trace when a step lacks a receipt");
            };
            let (_, tool, args, irreversible) = step_actions
                .iter()
                .find(|(id, _, _, _)| id == &plan_step.id)
                .ok_or("missing action payload for verified plan step")?;
            steps.push(TraceStep {
                seq,
                step_id: plan_step.id.clone(),
                tool: tool.clone(),
                args: args.clone(),
                receipt: receipt.to_owned(),
                irreversible: *irreversible,
            });
        }
        Ok(Self {
            trace_id: trace_id.into(),
            goal: goal.into(),
            steps,
        })
    }

    /// Converts an `AF-22` zero-token slot-bound `ZeroTokenReplayPlan` directly
    /// into a deterministic `ReplayTrace`, preserving `irreversible = true` on
    /// every `Committing` step so `LiteReplayRunner` fails closed without consent.
    pub fn from_zero_token_plan(
        trace_id: impl Into<String>,
        goal: impl Into<String>,
        plan: &super::macro_miner::ZeroTokenReplayPlan,
    ) -> Result<Self, &'static str> {
        if plan.steps.is_empty() {
            return Err("cannot export empty zero-token replay plan");
        }
        let mut steps = Vec::with_capacity(plan.steps.len());
        for (seq, obs) in plan.steps.iter().enumerate() {
            let (tool, args) = match &obs.op {
                super::macro_miner::StepOp::Click { target } => (
                    "Click".to_owned(),
                    serde_json::json!({"target": target, "app": obs.app, "role": obs.role}),
                ),
                super::macro_miner::StepOp::Type { field, value } => (
                    "Type".to_owned(),
                    serde_json::json!({"field": field, "text": value, "app": obs.app, "role": obs.role}),
                ),
                super::macro_miner::StepOp::OpenUrl { domain, path } => (
                    "Browser".to_owned(),
                    serde_json::json!({"action": "navigate", "domain": domain, "path": path}),
                ),
            };
            steps.push(TraceStep {
                seq,
                step_id: format!("m{}_s{seq}", plan.macro_id),
                tool,
                args,
                receipt: format!("macro_{}_verified", plan.macro_id),
                irreversible: obs.safety == super::macro_miner::SafetyClass::Committing,
            });
        }
        Ok(Self {
            trace_id: trace_id.into(),
            goal: goal.into(),
            steps,
        })
    }

    /// Persists the trace as a `0600` JSONL file (header line + one JSON line per step).
    pub fn save_jsonl_0600(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(path).map_err(|e| e.to_string())?;
        let header = serde_json::json!({
            "kind": "trace_header",
            "trace_id": self.trace_id,
            "goal": self.goal,
            "step_count": self.steps.len(),
        });
        writeln!(file, "{}", serde_json::to_string(&header).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        for step in &self.steps {
            writeln!(file, "{}", serde_json::to_string(step).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Loads a replay trace from JSONL.
    pub fn load_jsonl(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let mut lines = raw.lines().filter(|l| !l.trim().is_empty());
        let header_line = lines.next().ok_or("empty replay trace file")?;
        let header: Value = serde_json::from_str(header_line).map_err(|e| e.to_string())?;
        if header["kind"].as_str() != Some("trace_header") {
            return Err("invalid replay trace header kind (expected trace_header)".into());
        }
        let expected_steps = header["step_count"]
            .as_u64()
            .ok_or("missing integer step_count in trace header")? as usize;
        let trace_id = header["trace_id"]
            .as_str()
            .ok_or("missing trace_id")?
            .to_owned();
        let goal = header["goal"].as_str().ok_or("missing goal")?.to_owned();
        let mut steps = Vec::new();
        for line in lines {
            let step: TraceStep = serde_json::from_str(line).map_err(|e| e.to_string())?;
            steps.push(step);
        }
        if steps.len() != expected_steps {
            return Err(format!(
                "replay trace step_count mismatch: header says {expected_steps}, file has {}",
                steps.len()
            ));
        }
        Ok(Self {
            trace_id,
            goal,
            steps,
        })
    }
}

/// Model-free Lite replay runner (`0` LLM tokens) with strict fail-closed safety
/// on irreversible steps and immediate stop on first divergence.
pub struct LiteReplayRunner;

impl LiteReplayRunner {
    pub fn replay<F>(
        trace: &ReplayTrace,
        allow_irreversible: bool,
        mut execute: F,
    ) -> ReplayReport
    where
        F: FnMut(&TraceStep) -> Result<String, String>,
    {
        let mut replayed = 0usize;
        for step in &trace.steps {
            if step.irreversible && !allow_irreversible {
                return ReplayReport {
                    steps_replayed: replayed,
                    model_tokens_used: 0,
                    halted_at: Some((
                        step.seq,
                        format!("refused irreversible step '{}' in Lite replay without explicit approval", step.step_id),
                    )),
                };
            }
            match execute(step) {
                Ok(_) => replayed += 1,
                Err(why) => {
                    return ReplayReport {
                        steps_replayed: replayed,
                        model_tokens_used: 0,
                        halted_at: Some((step.seq, why)),
                    };
                }
            }
        }
        ReplayReport {
            steps_replayed: replayed,
            model_tokens_used: 0,
            halted_at: None,
        }
    }

    /// Model-free Lite replay (`0` LLM tokens) with bounded semantic self-healing (`AF-31`).
    /// Never auto-heals `irreversible` (Committing) steps; quarantines immediately on committing
    /// drift, ambiguous twins, low score, or exhausted heal budget.
    pub fn replay_with_self_heal<F, G>(
        trace: &ReplayTrace,
        allow_irreversible: bool,
        healer: &mut super::replay_healer::ReplaySelfHealer,
        mut execute: F,
        mut provide_heal_context: G,
    ) -> SelfHealReplayReport
    where
        F: FnMut(&TraceStep, Option<u64>) -> Result<String, String>,
        G: FnMut(
            &TraceStep,
        ) -> Option<(
            super::replay_healer::RecordedAnchor,
            Vec<super::replay_healer::LiveControl>,
        )>,
    {
        let mut replayed = 0usize;
        let mut healed = 0usize;
        for step in &trace.steps {
            if step.irreversible && !allow_irreversible {
                return SelfHealReplayReport {
                    steps_replayed: replayed,
                    steps_healed: healed,
                    model_tokens_used: 0,
                    quarantined: false,
                    halted_at: Some((
                        step.seq,
                        format!(
                            "refused irreversible step '{}' in Lite replay without explicit approval",
                            step.step_id
                        ),
                    )),
                };
            }
            match execute(step, None) {
                Ok(_) => replayed += 1,
                Err(first_err) => {
                    if step.irreversible {
                        return SelfHealReplayReport {
                            steps_replayed: replayed,
                            steps_healed: healed,
                            model_tokens_used: 0,
                            quarantined: true,
                            halted_at: Some((
                                step.seq,
                                format!(
                                    "quarantined committing drift on '{}': {first_err}",
                                    step.step_id
                                ),
                            )),
                        };
                    }
                    let Some((expected, live_controls)) = provide_heal_context(step) else {
                        return SelfHealReplayReport {
                            steps_replayed: replayed,
                            steps_healed: healed,
                            model_tokens_used: 0,
                            quarantined: false,
                            halted_at: Some((step.seq, first_err)),
                        };
                    };
                    match healer.try_heal_step(&expected, &live_controls) {
                        super::replay_healer::HealOutcome::Healed { matched_id, .. } => {
                            match execute(step, Some(matched_id)) {
                                Ok(_) => {
                                    replayed += 1;
                                    healed += 1;
                                }
                                Err(retry_err) => {
                                    return SelfHealReplayReport {
                                        steps_replayed: replayed,
                                        steps_healed: healed,
                                        model_tokens_used: 0,
                                        quarantined: true,
                                        halted_at: Some((step.seq, retry_err)),
                                    };
                                }
                            }
                        }
                        super::replay_healer::HealOutcome::QuarantineCommittingDrift { reason }
                        | super::replay_healer::HealOutcome::QuarantineAndEscalate { reason } => {
                            return SelfHealReplayReport {
                                steps_replayed: replayed,
                                steps_healed: healed,
                                model_tokens_used: 0,
                                quarantined: true,
                                halted_at: Some((step.seq, reason.to_owned())),
                            };
                        }
                    }
                }
            }
        }
        SelfHealReplayReport {
            steps_replayed: replayed,
            steps_healed: healed,
            model_tokens_used: 0,
            quarantined: false,
            halted_at: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pilot::task_state::PlanStep;
    use serde_json::json;

    #[test]
    fn refuses_unverified_machine_and_replays_verified_0600_trace_with_zero_tokens() {
        let mut running = TaskMachine::running();
        running.set_plan(vec![PlanStep::new("s1", "Open Notes", true)]).unwrap();
        assert!(
            ReplayTrace::from_verified_machine("t0", "Open Notes", &running, &[]).is_err(),
            "must refuse non-succeeded machine"
        );

        let mut ok = TaskMachine::running();
        ok.set_plan(vec![
            PlanStep::new("s1", "Open Notes", true),
            PlanStep::new("s2", "Type daily log", true).with_deps(["s1"]),
            PlanStep::new("s3", "Send summary", true).with_deps(["s2"]),
        ])
        .unwrap();
        ok.complete_step("s1", "Notes frontmost").unwrap();
        ok.complete_step("s2", "typed 42 chars").unwrap();
        ok.complete_step("s3", "sent confirmed").unwrap();
        assert_eq!(
            ok.assess_and_complete("changed", true, None),
            crate::pilot::task_state::AssessorVerdict::Approved
        );

        let actions = vec![
            ("s1".into(), "App".into(), json!({"mode": "launch", "name": "Notes"}), false),
            ("s2".into(), "Type".into(), json!({"text": "Daily log"}), false),
            ("s3".into(), "Click".into(), json!({"label": 10}), true),
        ];
        let trace = ReplayTrace::from_verified_machine("trace-1", "Daily log", &ok, &actions).unwrap();

        let td = std::env::temp_dir().join(format!("wmcp-replay-trace-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        let path = td.join("trace-1.jsonl");
        trace.save_jsonl_0600(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let loaded = ReplayTrace::load_jsonl(&path).unwrap();
        assert_eq!(loaded, trace);

        // Lite replay with allow_irreversible=false runs s1+s2 at 0 tokens and halts safely before s3!
        let mut ran = Vec::new();
        let r1 = LiteReplayRunner::replay(&loaded, false, |step| {
            ran.push(step.step_id.clone());
            Ok("ok".into())
        });
        assert_eq!(r1.model_tokens_used, 0);
        assert_eq!(r1.steps_replayed, 2);
        assert_eq!(ran, vec!["s1", "s2"]);
        assert!(r1.halted_at.as_ref().is_some_and(|(seq, msg)| *seq == 2 && msg.contains("irreversible")));

        // With explicit approval, all 3 steps replay deterministically with 0 model tokens.
        let r2 = LiteReplayRunner::replay(&loaded, true, |_| Ok("ok".into()));
        assert_eq!(r2.model_tokens_used, 0);
        assert_eq!(r2.steps_replayed, 3);
        assert!(r2.halted_at.is_none());
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn rejects_tampered_header_kind_or_step_count_mismatch() {
        let td = std::env::temp_dir().join(format!("wmcp-replay-tamper-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();

        let bad_kind = td.join("bad_kind.jsonl");
        std::fs::write(
            &bad_kind,
            "{\"kind\":\"other\",\"trace_id\":\"t1\",\"goal\":\"g\",\"step_count\":0}\n",
        )
        .unwrap();
        let err1 = ReplayTrace::load_jsonl(&bad_kind).unwrap_err();
        assert!(err1.contains("trace_header"), "{err1}");

        let truncated = td.join("truncated.jsonl");
        std::fs::write(
            &truncated,
            "{\"kind\":\"trace_header\",\"trace_id\":\"t1\",\"goal\":\"g\",\"step_count\":2}\n\
             {\"seq\":0,\"step_id\":\"s1\",\"tool\":\"App\",\"args\":{},\"receipt\":\"ok\",\"irreversible\":false}\n",
        )
        .unwrap();
        let err2 = ReplayTrace::load_jsonl(&truncated).unwrap_err();
        assert!(err2.contains("step_count mismatch"), "{err2}");

        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn zero_token_macro_plan_bridges_into_lite_replay_with_committing_guard() {
        use super::super::macro_miner::{mine_verified_runs, ObservedStep, SafetyClass, StepOp};
        let mk = |email: &str| {
            vec![
                ObservedStep {
                    app: "Mail".into(),
                    role: "AXTextField".into(),
                    op: StepOp::Type {
                        field: "To".into(),
                        value: email.into(),
                    },
                    safety: SafetyClass::Undoable,
                },
                ObservedStep {
                    app: "Mail".into(),
                    role: "AXButton".into(),
                    op: StepOp::Click {
                        target: "Send".into(),
                    },
                    safety: SafetyClass::Committing,
                },
            ]
        };
        let macros = mine_verified_runs(&[mk("a@example.com"), mk("b@example.com")], 2, 4, 2, 1);
        let plan = macros[0].instantiate_zero_token(&["c@example.com"]).unwrap();
        let trace = ReplayTrace::from_zero_token_plan("macro-mail", "Send mail", &plan).unwrap();

        let r_blocked = LiteReplayRunner::replay(&trace, false, |_| Ok("ok".into()));
        assert_eq!(r_blocked.model_tokens_used, 0);
        assert_eq!(r_blocked.steps_replayed, 1);
        assert!(r_blocked
            .halted_at
            .as_ref()
            .is_some_and(|(seq, msg)| *seq == 1 && msg.contains("irreversible")));

        let r_ok = LiteReplayRunner::replay(&trace, true, |_| Ok("ok".into()));
        assert_eq!(r_ok.model_tokens_used, 0);
        assert_eq!(r_ok.steps_replayed, 2);
        assert!(r_ok.halted_at.is_none());
    }

    #[test]
    fn replay_with_self_heal_rescues_non_committing_drift_and_quarantines_committing_drift() {
        use super::super::replay_healer::{
            LiveControl, RecordedAnchor, ReplaySelfHealer, SafetyClass,
        };

        let trace = ReplayTrace {
            trace_id: "heal-1".into(),
            goal: "Export and send".into(),
            steps: vec![
                TraceStep {
                    seq: 0,
                    step_id: "export".into(),
                    tool: "Click".into(),
                    args: json!({"target": "Export PDF"}),
                    receipt: "ok".into(),
                    irreversible: false,
                },
                TraceStep {
                    seq: 1,
                    step_id: "send".into(),
                    tool: "Click".into(),
                    args: json!({"target": "Send"}),
                    receipt: "ok".into(),
                    irreversible: true,
                },
            ],
        };

        let mut healer = ReplaySelfHealer::new(2);
        let mut healed_ids = Vec::new();
        let rep = LiteReplayRunner::replay_with_self_heal(
            &trace,
            true,
            &mut healer,
            |step, healed_id| match (step.step_id.as_str(), healed_id) {
                ("export", None) => Err("missing exact label 'Export PDF'".into()),
                ("export", Some(id)) => {
                    healed_ids.push(id);
                    Ok("healed".into())
                }
                ("send", None) => Err("missing exact label 'Send'".into()),
                _ => Ok("ok".into()),
            },
            |_step| {
                Some((
                    RecordedAnchor {
                        role: "AXButton".into(),
                        label: "Export PDF".into(),
                        neighbors: vec!["Share".into(), "Print".into()],
                        norm_x: 0.80,
                        norm_y: 0.10,
                        dhash64: Some(0xABCD_1234),
                        safety: SafetyClass::Undoable,
                    },
                    vec![LiveControl {
                        id: 42,
                        role: "AXButton".into(),
                        label: "Export as PDF".into(),
                        neighbors: vec!["Share".into(), "Print".into()],
                        norm_x: 0.82,
                        norm_y: 0.11,
                        dhash64: Some(0xABCD_1235),
                    }],
                ))
            },
        );
        assert_eq!(rep.model_tokens_used, 0);
        assert_eq!(rep.steps_replayed, 1);
        assert_eq!(rep.steps_healed, 1);
        assert_eq!(healed_ids, vec![42]);
        assert_eq!(healer.heals_used(), 1);
        assert!(rep.quarantined);
        assert!(rep
            .halted_at
            .as_ref()
            .is_some_and(|(seq, msg)| *seq == 1 && msg.contains("committing drift")));
    }
}
