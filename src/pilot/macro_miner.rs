//! Deterministic Parameterized Routine Distiller & Zero-Token Slot-Bound Replay
//! Bridge (`AF-22`).
//!
//! Mines repeated multi-step workflows strictly from verified `Succeeded` runs
//! using canonical `BTreeMap` tie-breaking (zero `HashMap` nondeterminism),
//! validates typed slot arguments (`Email`, `FilePath`, `UrlPath`, `Text`)
//! against control-character and `..` traversal injection, preserves sticky
//! `requires_confirm_at` countdown barriers on `Committing` steps, quarantines
//! macros on first layout drift, and bridges directly to zero-token `ReplayTrace`.

#![forbid(unsafe_code)]

use super::routes::{RecordedTransition, SafetyClass as RouteSafety};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SafetyClass {
    Free,
    Undoable,
    Committing,
}

impl From<RouteSafety> for SafetyClass {
    fn from(s: RouteSafety) -> Self {
        match s {
            RouteSafety::Free => Self::Free,
            RouteSafety::Undoable => Self::Undoable,
            RouteSafety::Committing => Self::Committing,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotKind {
    Text,
    Email,
    FilePath,
    UrlPath,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum StepOp {
    Click { target: String },
    Type { field: String, value: String },
    OpenUrl { domain: String, path: String },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum OpSkeleton {
    Click { target: String },
    Type { field: String },
    OpenUrl { domain: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedStep {
    pub app: String,
    pub role: String,
    pub op: StepOp,
    pub safety: SafetyClass,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct StepKey {
    app: String,
    role: String,
    op: OpSkeleton,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParamBinding {
    Constant(String),
    Slot(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DistilledStep {
    pub app: String,
    pub role: String,
    pub op: OpSkeleton,
    pub binding: Option<ParamBinding>,
    pub safety: SafetyClass,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DistilledMacro {
    pub id: usize,
    pub steps: Vec<DistilledStep>,
    pub slot_kinds: Vec<SlotKind>,
    pub support: usize,
    pub requires_confirm_at: Option<usize>,
    pub quarantined: bool,
    pub last_verified_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZeroTokenReplayPlan {
    pub macro_id: usize,
    pub steps: Vec<ObservedStep>,
    pub requires_confirm_at: Option<usize>,
    pub model_tokens_used: u64,
}

fn key_of(s: &ObservedStep) -> StepKey {
    let op = match &s.op {
        StepOp::Click { target } => OpSkeleton::Click {
            target: target.clone(),
        },
        StepOp::Type { field, .. } => OpSkeleton::Type {
            field: field.clone(),
        },
        StepOp::OpenUrl { domain, .. } => OpSkeleton::OpenUrl {
            domain: domain.clone(),
        },
    };
    StepKey {
        app: s.app.to_ascii_lowercase(),
        role: s.role.clone(),
        op,
    }
}

fn payload_of(op: &StepOp) -> Option<&str> {
    match op {
        StepOp::Click { .. } => None,
        StepOp::Type { value, .. } => Some(value.as_str()),
        StepOp::OpenUrl { path, .. } => Some(path.as_str()),
    }
}

fn is_abs_file_path(t: &str) -> bool {
    t.starts_with('/')
        || t.starts_with("\\\\")
        || (t.len() >= 3
            && t.as_bytes()[0].is_ascii_alphabetic()
            && t.as_bytes()[1] == b':'
            && (t.as_bytes()[2] == b'\\' || t.as_bytes()[2] == b'/'))
}

fn infer_slot_kind(op: &OpSkeleton, samples: &[String]) -> SlotKind {
    if matches!(op, OpSkeleton::OpenUrl { .. }) {
        return SlotKind::UrlPath;
    }
    if !samples.is_empty()
        && samples
            .iter()
            .all(|s| s.contains('@') && !s.contains(char::is_whitespace))
    {
        return SlotKind::Email;
    }
    if !samples.is_empty() && samples.iter().all(|s| is_abs_file_path(s.trim())) {
        return SlotKind::FilePath;
    }
    SlotKind::Text
}

fn validate_slot_arg(kind: SlotKind, arg: &str) -> Result<(), &'static str> {
    if arg.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("invalid_empty_or_control_slot_arg");
    }
    let t = arg.trim();
    if t.is_empty() {
        return Err("invalid_empty_or_control_slot_arg");
    }
    match kind {
        SlotKind::Email => {
            let parts: Vec<&str> = t.split('@').collect();
            if parts.len() != 2
                || parts[0].is_empty()
                || !parts[1].contains('.')
                || t.contains(char::is_whitespace)
            {
                return Err("invalid_email_slot_arg");
            }
        }
        SlotKind::FilePath => {
            if !is_abs_file_path(t)
                || t.split(|c| c == '/' || c == '\\').any(|seg| seg == "..")
            {
                return Err("invalid_or_traversal_file_path_slot_arg");
            }
        }
        SlotKind::UrlPath => {
            if !t.starts_with('/') || t.contains("..") || t.contains(char::is_whitespace) {
                return Err("invalid_url_path_slot_arg");
            }
        }
        SlotKind::Text => {}
    }
    Ok(())
}

/// Deterministically mines parameterized macros strictly from verified `Succeeded` runs.
pub fn mine_verified_runs(
    verified_runs: &[Vec<ObservedStep>],
    min_steps: usize,
    max_steps: usize,
    min_support: usize,
    now_ms: u64,
) -> Vec<DistilledMacro> {
    let min_steps = min_steps.max(2);
    let max_steps = max_steps.max(min_steps);
    let min_support = min_support.max(2);

    let run_keys: Vec<Vec<StepKey>> = verified_runs
        .iter()
        .map(|r| r.iter().map(key_of).collect())
        .collect();

    let mut candidates: BTreeMap<Vec<StepKey>, Vec<(usize, usize)>> = BTreeMap::new();
    for (r_idx, keys) in run_keys.iter().enumerate() {
        let hi = max_steps.min(keys.len());
        for len in min_steps..=hi {
            for start in 0..=(keys.len() - len) {
                let pat = keys[start..start + len].to_vec();
                let occs = candidates.entry(pat).or_default();
                let overlaps = occs
                    .last()
                    .is_some_and(|&(pr, ps)| pr == r_idx && start < ps + len);
                if !overlaps {
                    occs.push((r_idx, start));
                }
            }
        }
    }

    let mut ranked: Vec<(Vec<StepKey>, Vec<(usize, usize)>)> = candidates
        .into_iter()
        .filter(|(_, occs)| occs.len() >= min_support)
        .collect();

    ranked.sort_by(|(pa, oa), (pb, ob)| {
        let ga = pa.len().saturating_sub(1) * oa.len();
        let gb = pb.len().saturating_sub(1) * ob.len();
        gb.cmp(&ga)
            .then_with(|| pb.len().cmp(&pa.len()))
            .then_with(|| ob.len().cmp(&oa.len()))
            .then_with(|| pa.cmp(pb))
    });

    let mut claimed: Vec<Vec<bool>> = verified_runs.iter().map(|r| vec![false; r.len()]).collect();
    let mut out = Vec::new();

    for (pat, occs) in ranked {
        let len = pat.len();
        let mut accepted = Vec::new();
        for &(r_idx, start) in &occs {
            if !claimed[r_idx][start..start + len].iter().any(|&c| c) {
                for flag in &mut claimed[r_idx][start..start + len] {
                    *flag = true;
                }
                accepted.push((r_idx, start));
            }
        }
        if accepted.len() < min_support {
            continue;
        }
        let mut steps = Vec::with_capacity(len);
        let mut slot_vectors: Vec<Vec<String>> = Vec::new();
        let mut slot_kinds: Vec<SlotKind> = Vec::new();
        let mut requires_confirm_at: Option<usize> = None;

        for (step_idx, sk) in pat.iter().enumerate() {
            let mut vals: Vec<Option<String>> = Vec::with_capacity(accepted.len());
            let mut worst_safety = SafetyClass::Free;
            for &(r_idx, start) in &accepted {
                let ev = &verified_runs[r_idx][start + step_idx];
                if ev.safety > worst_safety {
                    worst_safety = ev.safety;
                }
                vals.push(payload_of(&ev.op).map(str::to_owned));
            }
            if worst_safety == SafetyClass::Committing && requires_confirm_at.is_none() {
                requires_confirm_at = Some(step_idx);
            }
            let binding = if vals.iter().all(Option::is_none) {
                None
            } else {
                let concrete: Vec<String> =
                    vals.into_iter().map(Option::unwrap_or_default).collect();
                if concrete.iter().all(|v| v == &concrete[0]) {
                    Some(ParamBinding::Constant(concrete[0].clone()))
                } else if let Some(idx) = slot_vectors.iter().position(|sv| sv == &concrete) {
                    Some(ParamBinding::Slot(idx))
                } else {
                    let idx = slot_vectors.len();
                    slot_kinds.push(infer_slot_kind(&sk.op, &concrete));
                    slot_vectors.push(concrete);
                    Some(ParamBinding::Slot(idx))
                }
            };
            steps.push(DistilledStep {
                app: sk.app.clone(),
                role: sk.role.clone(),
                op: sk.op.clone(),
                binding,
                safety: worst_safety,
            });
        }

        out.push(DistilledMacro {
            id: out.len(),
            steps,
            slot_kinds,
            support: accepted.len(),
            requires_confirm_at,
            quarantined: false,
            last_verified_ms: now_ms,
        });
    }
    out
}

impl DistilledMacro {
    #[allow(dead_code)]
    pub fn quarantine_on_drift(&mut self) {
        self.quarantined = true;
    }

    #[allow(dead_code)]
    pub fn instantiate_zero_token(
        &self,
        args: &[&str],
    ) -> Result<ZeroTokenReplayPlan, &'static str> {
        if self.quarantined {
            return Err("macro_quarantined_after_layout_drift");
        }
        if args.len() != self.slot_kinds.len() {
            return Err("slot_arity_mismatch");
        }
        for (&kind, &arg) in self.slot_kinds.iter().zip(args.iter()) {
            validate_slot_arg(kind, arg)?;
        }
        let mut concrete = Vec::with_capacity(self.steps.len());
        for st in &self.steps {
            let resolve = |b: &Option<ParamBinding>| -> Result<String, &'static str> {
                match b {
                    Some(ParamBinding::Constant(c)) => Ok(c.clone()),
                    Some(ParamBinding::Slot(idx)) => args
                        .get(*idx)
                        .map(|s| s.trim().to_owned())
                        .ok_or("slot_index_out_of_bounds"),
                    None => Err("missing_param_binding"),
                }
            };
            let op = match &st.op {
                OpSkeleton::Click { target } => StepOp::Click {
                    target: target.clone(),
                },
                OpSkeleton::Type { field } => StepOp::Type {
                    field: field.clone(),
                    value: resolve(&st.binding)?,
                },
                OpSkeleton::OpenUrl { domain } => StepOp::OpenUrl {
                    domain: domain.clone(),
                    path: resolve(&st.binding)?,
                },
            };
            concrete.push(ObservedStep {
                app: st.app.clone(),
                role: st.role.clone(),
                op,
                safety: st.safety,
            });
        }
        Ok(ZeroTokenReplayPlan {
            macro_id: self.id,
            steps: concrete,
            requires_confirm_at: self.requires_confirm_at,
            model_tokens_used: 0,
        })
    }
}

/// Bounded in-memory verified-run history and distilled macro catalog wired from `routes.rs`.
#[derive(Default)]
pub struct MacroLibrary {
    history: Vec<Vec<ObservedStep>>,
    macros: Vec<DistilledMacro>,
}

impl MacroLibrary {
    pub fn record_run(&mut self, run: Vec<ObservedStep>, now_ms: u64) {
        if run.len() < 2 {
            return;
        }
        if self.history.len() >= 64 {
            self.history.remove(0);
        }
        self.history.push(run);
        self.macros = mine_verified_runs(&self.history, 2, 8, 2, now_ms);
    }

    #[allow(dead_code)]
    pub fn macros(&self) -> &[DistilledMacro] {
        &self.macros
    }
}

pub fn global_macro_library() -> &'static Mutex<MacroLibrary> {
    static LIB: OnceLock<Mutex<MacroLibrary>> = OnceLock::new();
    LIB.get_or_init(|| Mutex::new(MacroLibrary::default()))
}

/// Bridges verified `RecordedTransition` runs from `routes.rs` into the global
/// parameterized routine distiller.
pub fn record_verified_transitions(transitions: &[RecordedTransition], now_ms: u64) {
    if transitions.len() < 2 {
        return;
    }
    let steps: Vec<ObservedStep> = transitions
        .iter()
        .map(|tr| {
            let verb = tr.action_verb.to_ascii_lowercase();
            let op = if verb == "type" || verb == "fill" {
                StepOp::Type {
                    field: tr.anchor_name.clone(),
                    value: tr.to_sig.clone(),
                }
            } else {
                StepOp::Click {
                    target: tr.anchor_name.clone(),
                }
            };
            ObservedStep {
                app: tr.app.clone(),
                role: tr.anchor_role.clone(),
                op,
                safety: tr.safety.into(),
            }
        })
        .collect();
    if let Ok(mut lib) = global_macro_library().lock() {
        lib.record_run(steps, now_ms);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invoice_run(email: &str, path: &str, commit_send: bool) -> Vec<ObservedStep> {
        vec![
            ObservedStep {
                app: "Mail".into(),
                role: "AXButton".into(),
                op: StepOp::Click {
                    target: "Compose".into(),
                },
                safety: SafetyClass::Free,
            },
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
                role: "AXTextField".into(),
                op: StepOp::Type {
                    field: "Attachment".into(),
                    value: path.into(),
                },
                safety: SafetyClass::Undoable,
            },
            ObservedStep {
                app: "Mail".into(),
                role: "AXButton".into(),
                op: StepOp::Click {
                    target: "Send".into(),
                },
                safety: if commit_send {
                    SafetyClass::Committing
                } else {
                    SafetyClass::Undoable
                },
            },
        ]
    }

    #[test]
    fn mines_deterministically_validates_slots_preserves_confirm_and_quarantines_on_drift() {
        let runs = vec![
            invoice_run("alice@example.com", "/tmp/inv_q1.pdf", false),
            invoice_run("bob@example.com", "/tmp/inv_q2.pdf", true),
        ];
        let mut macros_a = mine_verified_runs(&runs, 2, 6, 2, 1000);
        let macros_b = mine_verified_runs(&runs, 2, 6, 2, 1000);
        assert_eq!(macros_a, macros_b);
        assert_eq!(macros_a.len(), 1);

        let m = &mut macros_a[0];
        assert_eq!(m.slot_kinds, vec![SlotKind::Email, SlotKind::FilePath]);
        assert_eq!(m.requires_confirm_at, Some(3));

        assert_eq!(
            m.instantiate_zero_token(&["not-an-email", "/tmp/ok.pdf"]),
            Err("invalid_email_slot_arg")
        );
        assert_eq!(
            m.instantiate_zero_token(&["carol@example.com", "/tmp/../etc/passwd"]),
            Err("invalid_or_traversal_file_path_slot_arg")
        );
        assert_eq!(
            m.instantiate_zero_token(&["carol@example.com", "C:\\tmp\\..\\secret.txt"]),
            Err("invalid_or_traversal_file_path_slot_arg")
        );
        assert_eq!(
            m.instantiate_zero_token(&["carol@example.com\n", "/tmp/ok.pdf"]),
            Err("invalid_empty_or_control_slot_arg")
        );

        let plan = m
            .instantiate_zero_token(&["carol@example.com", "/tmp/inv_q3.pdf"])
            .expect("valid slots");
        assert_eq!(plan.model_tokens_used, 0);
        assert_eq!(plan.requires_confirm_at, Some(3));
        assert_eq!(plan.steps.len(), 4);

        m.quarantine_on_drift();
        assert_eq!(
            m.instantiate_zero_token(&["carol@example.com", "/tmp/inv_q3.pdf"]),
            Err("macro_quarantined_after_layout_drift")
        );
    }
}
