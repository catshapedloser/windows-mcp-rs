//! Deterministic Multi-Step `Batch` Pre-Flight Validator (`AF-40`).
//!
//! Validates an entire `Batch` step DAG (`<= 128` steps, matching `agent.rs::BATCH_MAX_STEPS`)
//! BEFORE step 1 runs so malformed, cyclic, recursive, offline-peer, missing-background-target,
//! or unguarded parallel committing batches fail fast with typed actionable hints and zero
//! partial side effects.

#![forbid(unsafe_code)]

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

pub const MAX_BATCH_STEPS: usize = 128;

/// Frozen 25-tool MCP surface (plus hub `Computers`), with recursive `Batch` excluded.
const ALLOWED_SUB_TOOLS: &[&str] = &[
    "App",
    "Browser",
    "Click",
    "Clipboard",
    "Computers",
    "DisplayInventory",
    "FileSystem",
    "Look",
    "Move",
    "MultiEdit",
    "MultiSelect",
    "Notification",
    "PowerShell",
    "Process",
    "Registry",
    "ReportProblem",
    "Scrape",
    "Screenshot",
    "Scroll",
    "Shortcut",
    "SiteMemory",
    "Snapshot",
    "Type",
    "Wait",
    "WaitFor",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DepRef {
    Id(String),
    Index(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchStepSpec {
    pub id: String,
    pub tool: String,
    pub depends_on: Vec<DepRef>,
    pub computer: Option<String>,
    pub background: bool,
    pub has_explicit_bg_target: bool,
    pub is_committing: bool,
    pub has_confirm_barrier: bool,
    pub click_xy: Option<(i32, i32)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchPreflightInput {
    pub steps: Vec<BatchStepSpec>,
    pub parallel: bool,
    pub on_error_continue: bool,
    /// When `Some`, any step naming a `computer` must appear in this normalized online set.
    /// When `None`, peer-computer online membership checks are skipped (e.g. standalone/non-hub).
    pub online_computers: Option<Vec<String>>,
    /// Explicitly known offline/unauthorized peers (always rejected when targeted).
    pub offline_computers: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PreflightDefectKind {
    EmptyOrOversizedBatch,
    DuplicateStepId,
    UnknownOrRecursiveTool,
    DanglingDependency,
    DependencyCycle,
    ContinueOnErrorWithDependencies,
    OfflinePeerComputer,
    BackgroundMissingTarget,
    UnguardedCommittingInParallel,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PreflightDefect {
    pub step_index: Option<usize>,
    pub kind: PreflightDefectKind,
    pub hint: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BatchPreflightVerdict {
    pub ok: bool,
    pub topo_order: Vec<usize>,
    pub defects: Vec<PreflightDefect>,
    pub warnings: Vec<String>,
}

impl BatchPreflightVerdict {
    pub fn format_error(&self) -> String {
        let mut parts = Vec::with_capacity(self.defects.len());
        for d in &self.defects {
            parts.push(format!("[{:?}] {}", d.kind, d.hint));
        }
        format!("Batch pre-flight failed before step 1: {}", parts.join("; "))
    }
}

pub fn is_known_sub_tool(tool: &str) -> bool {
    ALLOWED_SUB_TOOLS.contains(&tool)
}

pub fn preflight_validate_batch(input: &BatchPreflightInput) -> BatchPreflightVerdict {
    let mut defects = Vec::new();
    let mut warnings = Vec::new();
    let n = input.steps.len();

    if n == 0 || n > MAX_BATCH_STEPS {
        defects.push(PreflightDefect {
            step_index: None,
            kind: PreflightDefectKind::EmptyOrOversizedBatch,
            hint: format!("Batch requires 1..={MAX_BATCH_STEPS} steps, got {n}"),
        });
        return BatchPreflightVerdict {
            ok: false,
            topo_order: Vec::new(),
            defects,
            warnings,
        };
    }

    let online_set: Option<HashSet<String>> = input.online_computers.as_ref().map(|list| {
        list.iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    });
    let offline_set: HashSet<String> = input
        .offline_computers
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let mut id_to_idx: HashMap<&str, usize> = HashMap::with_capacity(n);
    for (idx, step) in input.steps.iter().enumerate() {
        if !step.id.is_empty() && id_to_idx.insert(step.id.as_str(), idx).is_some() {
            defects.push(PreflightDefect {
                step_index: Some(idx),
                kind: PreflightDefectKind::DuplicateStepId,
                hint: format!("Duplicate step id '{}' at step {}", step.id, idx),
            });
        }
        if step.tool == "Batch" || !is_known_sub_tool(&step.tool) {
            defects.push(PreflightDefect {
                step_index: Some(idx),
                kind: PreflightDefectKind::UnknownOrRecursiveTool,
                hint: format!(
                    "Unsupported or recursive tool '{}' at step {}",
                    step.tool, idx
                ),
            });
        }
        if let Some(ref peer) = step.computer {
            let norm = peer.trim().to_ascii_lowercase();
            let is_local_alias = matches!(norm.as_str(), "local" | "self" | "this");
            if norm.is_empty() {
                defects.push(PreflightDefect {
                    step_index: Some(idx),
                    kind: PreflightDefectKind::OfflinePeerComputer,
                    hint: format!("Target computer is empty at step {idx}"),
                });
            } else if !is_local_alias {
                let explicitly_offline = offline_set.contains(&norm);
                let missing_from_online = online_set
                    .as_ref()
                    .is_some_and(|set| !set.contains(&norm));
                if explicitly_offline || missing_from_online {
                    defects.push(PreflightDefect {
                        step_index: Some(idx),
                        kind: PreflightDefectKind::OfflinePeerComputer,
                        hint: format!("Target computer '{peer}' is offline or unknown before step {idx}"),
                    });
                }
            }
        }
        if step.background
            && matches!(step.tool.as_str(), "Click" | "Scroll" | "MultiSelect" | "Type")
            && !step.has_explicit_bg_target
        {
            defects.push(PreflightDefect {
                step_index: Some(idx),
                kind: PreflightDefectKind::BackgroundMissingTarget,
                hint: format!(
                    "Step {idx} ({}) sets background=true without window_handle/window/label/loc",
                    step.tool
                ),
            });
        }
        if step.is_committing
            && input.parallel
            && (!step.has_confirm_barrier || (idx > 0 && step.depends_on.is_empty()))
        {
            defects.push(PreflightDefect {
                step_index: Some(idx),
                kind: PreflightDefectKind::UnguardedCommittingInParallel,
                hint: format!(
                    "Committing step {idx} ({}) in parallel batch needs confirm_barrier + depends_on",
                    step.tool
                ),
            });
        }
        if idx > 0
            && step.tool == "Click"
            && input.steps[idx - 1].tool == "Click"
            && step.click_xy.is_some()
            && step.click_xy == input.steps[idx - 1].click_xy
        {
            warnings.push(format!(
                "Steps {} and {} repeat identical Click coords without Wait",
                idx - 1,
                idx
            ));
        }
    }

    // Build DAG edges & run Kahn's topological sort for O(V + E) cycle detection.
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indegree: Vec<usize> = vec![0; n];
    let mut any_dep = false;

    for (idx, step) in input.steps.iter().enumerate() {
        let mut seen_dep = HashSet::new();
        for dep in &step.depends_on {
            any_dep = true;
            let resolved = match dep {
                DepRef::Id(name) => id_to_idx.get(name.as_str()).copied(),
                DepRef::Index(i) if *i < n => Some(*i),
                DepRef::Index(_) => None,
            };
            if let Some(dep_idx) = resolved {
                if dep_idx == idx {
                    defects.push(PreflightDefect {
                        step_index: Some(idx),
                        kind: PreflightDefectKind::DependencyCycle,
                        hint: format!("Step {idx} ('{}') depends on itself", step.id),
                    });
                } else if seen_dep.insert(dep_idx) {
                    adj[dep_idx].push(idx);
                    indegree[idx] += 1;
                }
            } else {
                defects.push(PreflightDefect {
                    step_index: Some(idx),
                    kind: PreflightDefectKind::DanglingDependency,
                    hint: format!("Step {idx} depends on unknown step '{dep:?}'"),
                });
            }
        }
    }

    if any_dep && input.on_error_continue {
        defects.push(PreflightDefect {
            step_index: None,
            kind: PreflightDefectKind::ContinueOnErrorWithDependencies,
            hint: "Steps with depends_on cannot use on_error='continue'".into(),
        });
    }

    let mut q: VecDeque<usize> = VecDeque::new();
    for (i, &deg) in indegree.iter().enumerate() {
        if deg == 0 {
            q.push_back(i);
        }
    }
    let mut topo_order = Vec::with_capacity(n);
    while let Some(u) = q.pop_front() {
        topo_order.push(u);
        for &v in &adj[u] {
            indegree[v] -= 1;
            if indegree[v] == 0 {
                q.push_back(v);
            }
        }
    }
    if topo_order.len() < n
        && !defects
            .iter()
            .any(|d| d.kind == PreflightDefectKind::DependencyCycle)
    {
        defects.push(PreflightDefect {
            step_index: None,
            kind: PreflightDefectKind::DependencyCycle,
            hint: "Batch depends_on graph contains a dependency cycle".into(),
        });
    }

    BatchPreflightVerdict {
        ok: defects.is_empty(),
        topo_order: if defects.is_empty() {
            topo_order
        } else {
            Vec::new()
        },
        defects,
        warnings,
    }
}

fn has_non_empty_field(obj: Option<&serde_json::Map<String, Value>>, keys: &[&str]) -> bool {
    let Some(m) = obj else {
        return false;
    };
    for &k in keys {
        if let Some(v) = m.get(k) {
            match v {
                Value::Null => {}
                Value::String(s) if s.trim().is_empty() => {}
                Value::Array(a) if a.is_empty() => {}
                _ => return true,
            }
        }
    }
    false
}

fn extract_click_xy(step_args: &Value) -> Option<(i32, i32)> {
    let arr = step_args.get("loc").and_then(|v| v.as_array())?;
    if arr.len() >= 2 {
        let x = arr[0].as_i64()? as i32;
        let y = arr[1].as_i64()? as i32;
        return Some((x, y));
    }
    None
}

static CHECKED_TOTAL: AtomicU64 = AtomicU64::new(0);
static PASSED_TOTAL: AtomicU64 = AtomicU64::new(0);
static REJECTED_TOTAL: AtomicU64 = AtomicU64::new(0);

fn last_reject_store() -> &'static Mutex<Option<String>> {
    static LAST: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    LAST.get_or_init(|| Mutex::new(None))
}

/// Converts raw `Batch` JSON steps into typed `BatchPreflightInput`, resolves offline peers
/// against live `Hub` state (when configured), and validates BEFORE step 1 runs.
pub fn preflight_validate_json_batch(
    st: &crate::AppState,
    steps: &[Value],
    parallel: bool,
    default_on_error: &str,
) -> BatchPreflightVerdict {
    let mut offline_computers = Vec::new();
    if let Some(hub) = crate::client::reach(st) {
        let snap = hub.fleet_health_snapshot();
        for row in snap {
            let grade = row.get("grade").and_then(|v| v.as_str()).unwrap_or("");
            if matches!(grade, "offline" | "auth_error") {
                if let Some(name) = row.get("name").and_then(|v| v.as_str()) {
                    offline_computers.push(name.to_owned());
                }
            }
        }
    }

    let mut specs = Vec::with_capacity(steps.len());
    for step in steps {
        let tool = step
            .get("tool")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        let id = step
            .get("id")
            .or_else(|| step.get("save_as"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_owned();
        let step_args = step.get("args").cloned().unwrap_or_else(|| json!({}));
        let args_obj = step_args.as_object();
        let step_obj = step.as_object();

        let mut depends_on = Vec::new();
        if let Some(arr) = step.get("depends_on").and_then(|v| v.as_array()) {
            for dep in arr {
                if let Some(idx) = dep.as_u64() {
                    depends_on.push(DepRef::Index(idx as usize));
                } else if let Some(s) = dep.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    depends_on.push(DepRef::Id(s.to_owned()));
                }
            }
        }

        let raw_computer = step
            .get("computer")
            .or_else(|| step_args.get("computer"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let resolved_computer = if let (Some(ref c), Some(hub)) = (&raw_computer, crate::client::reach(st)) {
            match hub.resolve(Some(c)) {
                Ok(crate::hub::Target::Local) => None,
                Ok(crate::hub::Target::Remote(node)) => Some(node.name),
                Err(_) => {
                    offline_computers.push(c.clone());
                    Some(c.clone())
                }
            }
        } else {
            raw_computer
        };

        let background = step
            .get("background")
            .or_else(|| step_args.get("background"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let bg_keys = [
            "window_handle",
            "window",
            "label",
            "target_ref",
            "loc",
            "app",
            "id",
            "element_id",
        ];
        let has_explicit_bg_target =
            has_non_empty_field(args_obj, &bg_keys) || has_non_empty_field(step_obj, &bg_keys);

        let gr_label = crate::tools::extract_guardrail_label(&tool, &step_args);
        let is_committing = step
            .get("committing")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            || match tool.as_str() {
                "Click" | "Type" | "MultiEdit" => {
                    crate::safety_gate::classify_ui_action(gr_label).is_some()
                }
                "PowerShell" => crate::safety_gate::classify_shell_command(gr_label).is_some(),
                _ => false,
            };
        let has_confirm_barrier = step
            .get("confirm_barrier")
            .or_else(|| step.get("confirm"))
            .or_else(|| step_args.get("confirm_barrier"))
            .or_else(|| step_args.get("confirm"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let click_xy = if tool == "Click" {
            extract_click_xy(&step_args)
        } else {
            None
        };

        specs.push(BatchStepSpec {
            id,
            tool,
            depends_on,
            computer: resolved_computer,
            background,
            has_explicit_bg_target,
            is_committing,
            has_confirm_barrier,
            click_xy,
        });
    }

    let input = BatchPreflightInput {
        steps: specs,
        parallel,
        on_error_continue: default_on_error.eq_ignore_ascii_case("continue"),
        online_computers: None,
        offline_computers,
    };
    let verdict = preflight_validate_batch(&input);
    CHECKED_TOTAL.fetch_add(1, Ordering::Relaxed);
    if verdict.ok {
        PASSED_TOTAL.fetch_add(1, Ordering::Relaxed);
    } else {
        REJECTED_TOTAL.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut slot) = last_reject_store().lock() {
            *slot = Some(verdict.format_error());
        }
    }
    verdict
}

pub fn batch_preflight_status_json() -> Value {
    let last_reject = last_reject_store().lock().ok().and_then(|g| g.clone());
    json!({
        "max_steps": MAX_BATCH_STEPS,
        "allowed_sub_tools": ALLOWED_SUB_TOOLS.len(),
        "batches_checked": CHECKED_TOTAL.load(Ordering::Relaxed),
        "batches_passed": PASSED_TOTAL.load(Ordering::Relaxed),
        "batches_rejected": REJECTED_TOTAL.load(Ordering::Relaxed),
        "last_rejection": last_reject,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(id: &str, tool: &str, deps: &[&str]) -> BatchStepSpec {
        BatchStepSpec {
            id: id.into(),
            tool: tool.into(),
            depends_on: deps.iter().map(|s| DepRef::Id((*s).into())).collect(),
            computer: Some("mac-mini".into()),
            background: false,
            has_explicit_bg_target: false,
            is_committing: false,
            has_confirm_barrier: false,
            click_xy: None,
        }
    }

    #[test]
    fn validates_dag_cycles_recursive_batch_offline_peers_bg_target_and_parallel_committing() {
        let good = BatchPreflightInput {
            steps: vec![
                mk("s2", "Click", &["s1"]),
                mk("s1", "Snapshot", &[]),
                mk("s3", "WaitFor", &["s2"]),
            ],
            parallel: true,
            on_error_continue: false,
            online_computers: Some(vec!["mac-mini".into()]),
            offline_computers: vec![],
        };
        let v_ok = preflight_validate_batch(&good);
        assert!(v_ok.ok, "unexpected defects: {:?}", v_ok.defects);
        assert_eq!(v_ok.topo_order, vec![1, 0, 2]);

        let mut s_bg = mk("a", "Scroll", &["b"]);
        s_bg.background = true;
        s_bg.has_explicit_bg_target = false;
        let mut s_off = mk("b", "Click", &["a"]);
        s_off.computer = Some("windows".into());
        s_off.is_committing = true;
        s_off.has_confirm_barrier = false;
        let s_bad = mk("c", "Batch", &["missing_step"]);

        let bad = BatchPreflightInput {
            steps: vec![s_bg, s_off, s_bad],
            parallel: true,
            on_error_continue: true,
            online_computers: Some(vec!["mac-mini".into()]),
            offline_computers: vec![],
        };
        let v_bad = preflight_validate_batch(&bad);
        assert!(!v_bad.ok);
        let kinds: Vec<PreflightDefectKind> = v_bad.defects.iter().map(|d| d.kind).collect();
        assert!(kinds.contains(&PreflightDefectKind::BackgroundMissingTarget));
        assert!(kinds.contains(&PreflightDefectKind::OfflinePeerComputer));
        assert!(kinds.contains(&PreflightDefectKind::UnguardedCommittingInParallel));
        assert!(kinds.contains(&PreflightDefectKind::UnknownOrRecursiveTool));
        assert!(kinds.contains(&PreflightDefectKind::DanglingDependency));
        assert!(kinds.contains(&PreflightDefectKind::ContinueOnErrorWithDependencies));
        assert!(kinds.contains(&PreflightDefectKind::DependencyCycle));

        // Parallel committing step with confirm_barrier but missing depends_on still blocked
        let s_type = mk("t1", "Type", &[]);
        let mut s_send = mk("t2", "Click", &[]);
        s_send.is_committing = true;
        s_send.has_confirm_barrier = true;
        let race = BatchPreflightInput {
            steps: vec![s_type, s_send],
            parallel: true,
            on_error_continue: false,
            online_computers: Some(vec!["Mac-Mini".into()]),
            offline_computers: vec![],
        };
        let v_race = preflight_validate_batch(&race);
        assert!(!v_race.ok);
        assert_eq!(
            v_race.defects[0].kind,
            PreflightDefectKind::UnguardedCommittingInParallel
        );
    }

    #[test]
    fn supports_zero_based_index_deps_and_rejects_oversized_batches() {
        let mut s0 = mk("", "FileSystem", &[]);
        s0.computer = None;
        let mut s1 = mk("", "PowerShell", &[]);
        s1.computer = None;
        s1.depends_on = vec![DepRef::Index(0)];
        let ok = preflight_validate_batch(&BatchPreflightInput {
            steps: vec![s0, s1],
            parallel: true,
            on_error_continue: false,
            online_computers: None,
            offline_computers: vec![],
        });
        assert!(ok.ok);
        assert_eq!(ok.topo_order, vec![0, 1]);

        let oversized: Vec<BatchStepSpec> = (0..129).map(|i| mk(&format!("s{i}"), "Wait", &[])).collect();
        let v = preflight_validate_batch(&BatchPreflightInput {
            steps: oversized,
            parallel: false,
            on_error_continue: false,
            online_computers: None,
            offline_computers: vec![],
        });
        assert!(!v.ok);
        assert_eq!(v.defects[0].kind, PreflightDefectKind::EmptyOrOversizedBatch);
    }
}
