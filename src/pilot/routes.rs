//! Cross-Run App State Map & Composable Route Stitching (`AF-12`).
//!
//! Learns directed `(app, from_sig) --[action + anchor]--> to_sig` edges strictly
//! from verified `Succeeded` runs, persists them atomically (`0600`), composes
//! novel Prefix(Run A) + Suffix(Run B) paths via deterministic reliability-ordered
//! BFS, flags `Committing` steps fail-closed for countdown, and immediately
//! quarantines any edge on its first replay failure.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SafetyClass {
    Free,
    Undoable,
    Committing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteEdge {
    pub id: u64,
    pub app: String,
    pub from_sig: String,
    pub to_sig: String,
    pub action_verb: String,
    pub anchor_role: String,
    pub anchor_name: String,
    pub safety: SafetyClass,
    pub successes: u32,
    pub failures: u32,
    pub quarantined: bool,
    pub last_verified_ms: u64,
}

impl RouteEdge {
    pub fn reliability(&self) -> f64 {
        let total = self.successes + self.failures;
        if total == 0 {
            0.0
        } else {
            self.successes as f64 / total as f64
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedTransition {
    pub app: String,
    pub from_sig: String,
    pub to_sig: String,
    pub action_verb: String,
    pub anchor_role: String,
    pub anchor_name: String,
    pub safety: SafetyClass,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StitchedPlan {
    pub edges: Vec<RouteEdge>,
    pub requires_confirm_at: Option<usize>,
}

impl StitchedPlan {
    pub fn to_context_hint(&self) -> Option<String> {
        if self.edges.is_empty() {
            return None;
        }
        let steps: Vec<String> = self
            .edges
            .iter()
            .take(6)
            .map(|e| format!("{} '{}'", e.action_verb, e.anchor_name))
            .collect();
        let confirm = self
            .requires_confirm_at
            .map(|idx| format!("; confirm_at_step={}", idx + 1))
            .unwrap_or_default();
        Some(format!(
            "[RouteHint: {} ({} steps{confirm})]",
            steps.join(" -> "),
            self.edges.len()
        ))
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedRoutes {
    next_id: u64,
    edges: Vec<RouteEdge>,
}

#[derive(Default)]
pub struct AppRouteGraph {
    next_id: u64,
    edges: Vec<RouteEdge>,
    adj: HashMap<(String, String), Vec<usize>>,
}

impl AppRouteGraph {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    /// Ingests transitions strictly from a verified `Succeeded` run (never failed runs).
    pub fn record_verified_run(&mut self, transitions: &[RecordedTransition], now_ms: u64) {
        for tr in transitions {
            if tr.from_sig == tr.to_sig
                || tr.app.trim().is_empty()
                || tr.from_sig.trim().is_empty()
                || tr.to_sig.trim().is_empty()
            {
                continue;
            }
            let app = tr.app.to_ascii_lowercase();
            let key = (app.clone(), tr.from_sig.clone());
            if let Some(list) = self.adj.get(&key) {
                if let Some(&idx) = list.iter().find(|&&i| {
                    let e = &self.edges[i];
                    e.to_sig == tr.to_sig
                        && e.action_verb == tr.action_verb
                        && e.anchor_role == tr.anchor_role
                        && e.anchor_name == tr.anchor_name
                }) {
                    let e = &mut self.edges[idx];
                    e.successes = e.successes.saturating_add(1);
                    e.quarantined = false;
                    e.last_verified_ms = now_ms;
                    continue;
                }
            }
            self.next_id += 1;
            let idx = self.edges.len();
            self.edges.push(RouteEdge {
                id: self.next_id,
                app,
                from_sig: tr.from_sig.clone(),
                to_sig: tr.to_sig.clone(),
                action_verb: tr.action_verb.clone(),
                anchor_role: tr.anchor_role.clone(),
                anchor_name: tr.anchor_name.clone(),
                safety: tr.safety,
                successes: 1,
                failures: 0,
                quarantined: false,
                last_verified_ms: now_ms,
            });
            self.adj.entry(key).or_default().push(idx);
        }
        super::macro_miner::record_verified_transitions(transitions, now_ms);
        if let Ok(mut ant) = super::anticipator::global_anticipator().lock() {
            let now_s = now_ms / 1000;
            for tr in transitions {
                let sc = match tr.safety {
                    SafetyClass::Free => super::anticipator::SafetyClass::Free,
                    SafetyClass::Undoable => super::anticipator::SafetyClass::Undoable,
                    SafetyClass::Committing => super::anticipator::SafetyClass::Committing,
                };
                ant.observe(
                    super::anticipator::StepKey {
                        app: tr.app.to_ascii_lowercase(),
                        role: tr.anchor_role.clone(),
                        name: tr.anchor_name.clone(),
                    },
                    sc,
                    now_s,
                );
            }
        }
    }

    /// Immediately quarantines an edge on its first replay miss so stale routes
    /// after an app update never repeat errors.
    pub fn report_replay_failure(&mut self, edge_id: u64) -> bool {
        if let Some(e) = self.edges.iter_mut().find(|e| e.id == edge_id) {
            e.failures = e.failures.saturating_add(1);
            e.quarantined = true;
            return true;
        }
        false
    }

    /// Quarantines edges matching an app + anchor name when a habit replay misses.
    pub fn quarantine_by_anchor(&mut self, app: &str, anchor_name: &str) -> usize {
        let app_l = app.to_ascii_lowercase();
        let mut count = 0usize;
        for e in &mut self.edges {
            if e.app == app_l && e.anchor_name.eq_ignore_ascii_case(anchor_name) && !e.quarantined {
                e.failures = e.failures.saturating_add(1);
                e.quarantined = true;
                count += 1;
            }
        }
        if count > 0 {
            let _ = super::macro_miner::quarantine_macros_for_app(app);
            super::prewarm_cache::invalidate_on_mutation();
        }
        count
    }

    /// Deterministic reliability-ordered BFS shortest-path stitcher from `start_sig`
    /// to `goal_sig` within `app`, skipping quarantined edges and flagging any
    /// `Committing` step index fail-closed.
    pub fn stitch_route(
        &self,
        app: &str,
        start_sig: &str,
        goal_sig: &str,
        max_hops: usize,
    ) -> Option<StitchedPlan> {
        if start_sig == goal_sig {
            return Some(StitchedPlan {
                edges: Vec::new(),
                requires_confirm_at: None,
            });
        }
        let app_l = app.to_ascii_lowercase();
        let mut visited: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<(String, Vec<usize>)> = VecDeque::new();
        visited.insert(start_sig.to_owned());
        queue.push_back((start_sig.to_owned(), Vec::new()));

        while let Some((cur, path)) = queue.pop_front() {
            if path.len() >= max_hops {
                continue;
            }
            let key = (app_l.clone(), cur);
            let Some(neighbors) = self.adj.get(&key) else {
                continue;
            };
            let mut sorted = neighbors.clone();
            sorted.sort_by(|&a, &b| {
                self.edges[b]
                    .reliability()
                    .total_cmp(&self.edges[a].reliability())
                    .then_with(|| self.edges[a].id.cmp(&self.edges[b].id))
            });
            for idx in sorted {
                let edge = &self.edges[idx];
                if edge.quarantined {
                    continue;
                }
                let mut next_path = path.clone();
                next_path.push(idx);
                if edge.to_sig == goal_sig {
                    let edges: Vec<RouteEdge> =
                        next_path.into_iter().map(|i| self.edges[i].clone()).collect();
                    let requires_confirm_at =
                        edges.iter().position(|e| e.safety == SafetyClass::Committing);
                    return Some(StitchedPlan {
                        edges,
                        requires_confirm_at,
                    });
                }
                if visited.insert(edge.to_sig.clone()) {
                    queue.push_back((edge.to_sig.clone(), next_path));
                }
            }
        }
        None
    }

    /// Atomically persists the route graph to disk with `0600` permissions.
    pub fn save_0600(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir routes dir: {e}"))?;
        }
        let payload = PersistedRoutes {
            next_id: self.next_id,
            edges: self.edges.clone(),
        };
        let bytes = serde_json::to_vec(&payload).map_err(|e| format!("encode routes: {e}"))?;
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        {
            let mut opts = fs::OpenOptions::new();
            opts.create(true).write(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp).map_err(|e| format!("open routes tmp: {e}"))?;
            f.write_all(&bytes)
                .map_err(|e| format!("write routes tmp: {e}"))?;
            f.sync_all().map_err(|e| format!("fsync routes tmp: {e}"))?;
        }
        if fs::rename(&tmp, path).is_err() {
            let _ = fs::remove_file(&tmp);
            fs::write(path, &bytes).map_err(|e| format!("write routes fallback: {e}"))?;
        }
        Ok(())
    }

    pub fn load_or_empty(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::new();
        };
        let Ok(data) = serde_json::from_str::<PersistedRoutes>(&raw) else {
            return Self::new();
        };
        let mut g = Self {
            next_id: data.next_id,
            edges: data.edges,
            adj: HashMap::new(),
        };
        for (idx, e) in g.edges.iter().enumerate() {
            g.adj
                .entry((e.app.clone(), e.from_sig.clone()))
                .or_default()
                .push(idx);
        }
        g
    }

    /// Best-effort composable route lookup matching a spoken/typed utterance
    /// against learned target states for `app`. Checks `start_sig`, exact and
    /// case-insensitive front-app opening edges (as recorded by `habit::close()`),
    /// and `"start"` fallback.
    pub fn suggest_for_utterance(&self, app: &str, start_sig: &str, utterance: &str) -> Option<StitchedPlan> {
        let low = utterance.to_ascii_lowercase();
        let app_l = app.to_ascii_lowercase();
        let goal_sig = self
            .edges
            .iter()
            .filter(|e| e.app == app_l && !e.quarantined)
            .find(|e| {
                let target = e.to_sig.to_ascii_lowercase();
                target.len() >= 4 && low.contains(&target)
            })
            .map(|e| e.to_sig.clone())?;
        if let Some(plan) = self.stitch_route(&app_l, start_sig, &goal_sig, 8) {
            return Some(plan);
        }
        if !app.is_empty() && app != start_sig {
            if let Some(plan) = self.stitch_route(&app_l, app, &goal_sig, 8) {
                return Some(plan);
            }
        }
        if !app_l.is_empty() && app_l != start_sig && app_l != app {
            if let Some(plan) = self.stitch_route(&app_l, &app_l, &goal_sig, 8) {
                return Some(plan);
            }
        }
        if let Some(front_sig) = self
            .edges
            .iter()
            .find(|e| e.app == app_l && !e.quarantined && e.from_sig.eq_ignore_ascii_case(app))
            .map(|e| e.from_sig.clone())
        {
            if let Some(plan) = self.stitch_route(&app_l, &front_sig, &goal_sig, 8) {
                return Some(plan);
            }
        }
        if start_sig != "start" {
            return self.stitch_route(&app_l, "start", &goal_sig, 8);
        }
        None
    }
}

pub fn global_routes() -> &'static Mutex<AppRouteGraph> {
    static GRAPH: OnceLock<Mutex<AppRouteGraph>> = OnceLock::new();
    GRAPH.get_or_init(|| Mutex::new(AppRouteGraph::new()))
}

pub fn classify_action_safety(action_verb: &str, anchor_name: &str) -> SafetyClass {
    let low = anchor_name.to_ascii_lowercase();
    if ["send", "pay", "delete", "purchase", "submit", "publish", "transfer", "wire"]
        .iter()
        .any(|kw| low.contains(kw))
    {
        SafetyClass::Committing
    } else if matches!(action_verb, "Snapshot" | "Look" | "Screenshot") {
        SafetyClass::Free
    } else {
        SafetyClass::Undoable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tr(from: &str, to: &str, btn: &str, safety: SafetyClass) -> RecordedTransition {
        RecordedTransition {
            app: "BillingApp".into(),
            from_sig: from.into(),
            to_sig: to.into(),
            action_verb: "Click".into(),
            anchor_role: "button".into(),
            anchor_name: btn.into(),
            safety,
        }
    }

    #[test]
    fn stitches_prefix_of_run_a_with_suffix_of_run_b_and_flags_committing_step() {
        let mut graph = AppRouteGraph::new();
        graph.record_verified_run(
            &[
                tr("Home", "Workspace", "Open Workspace", SafetyClass::Undoable),
                tr("Workspace", "Invoices", "Invoices Tab", SafetyClass::Undoable),
                tr("Invoices", "InvoiceDetail", "Latest Invoice", SafetyClass::Free),
            ],
            1_000,
        );
        graph.record_verified_run(
            &[
                tr("Dashboard", "Invoices", "Jump Invoices", SafetyClass::Undoable),
                tr("Invoices", "ExportDialog", "Export", SafetyClass::Undoable),
                tr("ExportDialog", "CsvExported", "Send CSV", SafetyClass::Committing),
            ],
            2_000,
        );

        let plan = graph
            .stitch_route("BillingApp", "Home", "CsvExported", 8)
            .expect("must stitch Run A prefix + Run B suffix");
        let names: Vec<&str> = plan.edges.iter().map(|e| e.anchor_name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Open Workspace", "Invoices Tab", "Export", "Send CSV"]
        );
        assert_eq!(plan.requires_confirm_at, Some(3));
        let hint = plan.to_context_hint().unwrap();
        assert!(hint.contains("confirm_at_step=4"), "got {hint}");
    }

    #[test]
    fn auto_demotes_stale_edge_on_first_miss_and_reroutes_or_falls_back() {
        let mut graph = AppRouteGraph::new();
        graph.record_verified_run(
            &[
                tr("Home", "Settings", "Settings", SafetyClass::Undoable),
                tr("Settings", "ExportDone", "Quick Export", SafetyClass::Undoable),
            ],
            1_000,
        );
        graph.record_verified_run(
            &[
                tr("Settings", "Advanced", "Advanced", SafetyClass::Undoable),
                tr("Advanced", "ExportDone", "Full Export", SafetyClass::Undoable),
            ],
            2_000,
        );

        let p1 = graph.stitch_route("BillingApp", "Home", "ExportDone", 6).unwrap();
        assert_eq!(p1.edges.len(), 2);
        let stale_id = p1.edges[1].id;
        assert!(graph.report_replay_failure(stale_id));

        let p2 = graph.stitch_route("BillingApp", "Home", "ExportDone", 6).unwrap();
        assert_eq!(p2.edges.len(), 3);
        assert_eq!(p2.edges[2].anchor_name, "Full Export");

        assert!(graph.report_replay_failure(p2.edges[2].id));
        assert!(graph.stitch_route("BillingApp", "Home", "ExportDone", 6).is_none());
    }

    #[test]
    fn disk_persistence_roundtrip_and_zero_self_loop_edges() {
        let path = std::env::temp_dir().join(format!("pilot_routes_test_{}.json", std::process::id()));
        let _ = fs::remove_file(&path);
        let mut graph = AppRouteGraph::new();
        graph.record_verified_run(
            &[
                tr("Home", "Home", "NoOp", SafetyClass::Free),
                tr("Home", "Reports", "Reports", SafetyClass::Undoable),
            ],
            5_000,
        );
        assert_eq!(graph.edge_count(), 1);
        graph.save_0600(&path).unwrap();

        let reloaded = AppRouteGraph::load_or_empty(&path);
        let _ = fs::remove_file(&path);
        let plan = reloaded.stitch_route("BillingApp", "Home", "Reports", 4).unwrap();
        assert_eq!(plan.edges.len(), 1);
        assert_eq!(plan.edges[0].anchor_name, "Reports");
    }

    #[test]
    fn suggest_for_utterance_matches_both_start_and_front_app_opening_edges() {
        let mut graph = AppRouteGraph::new();
        graph.record_verified_run(
            &[
                tr("BillingApp", "after:Export", "Export", SafetyClass::Undoable),
                tr("after:Export", "export monthly ledger", "Confirm Export", SafetyClass::Undoable),
            ],
            1_000,
        );
        let from_front = graph
            .suggest_for_utterance("billingapp", "start", "please export monthly ledger now")
            .expect("must match front-app opening edge regardless of case");
        assert_eq!(from_front.edges.len(), 2);
        assert_eq!(from_front.edges[0].anchor_name, "Export");

        graph.record_verified_run(
            &[tr("start", "open billing inbox", "Inbox", SafetyClass::Free)],
            2_000,
        );
        let from_start = graph
            .suggest_for_utterance("BillingApp", "BillingApp", "can you open billing inbox")
            .expect("must fall back to start opening edge");
        assert_eq!(from_start.edges.len(), 1);
        assert_eq!(from_start.edges[0].anchor_name, "Inbox");
    }
}
