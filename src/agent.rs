//! Agent-level power tools:
//! - `Batch`: execute multi-step plans server-side in one MCP round-trip with durable checkpointing,
//!   crash-safe `resume: true`, `idempotency_key` deduplication, `parallel: true`, and anti-drift headers.
//! - `SiteMemory`: persistent per-site/per-app quirk memory + `ledger`, `history`, and `selftest` actions.
//! - `SnapshotDiff`: incremental snapshot diffing to cut token payload on repeated polls.
//! All logic here is 100% platform-independent so Windows and macOS share it directly.

use std::collections::{BTreeMap, HashSet};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::durable::{self, StepCheckpoint, TaskCheckpoint};
use crate::AppState;

/// Executes a list of tool calls server-side in one round-trip with optional per-step verification,
/// durable checkpointing (`task_id`, `resume`), `idempotency_key` deduplication, and `parallel` mode.
pub fn run_batch<'a>(st: &'a Arc<AppState>, a: &'a Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + 'a>> {
    Box::pin(run_batch_inner(st, a))
}


fn macros_path(cfg_dir: &std::path::Path) -> PathBuf {
    cfg_dir.join("macros.json")
}

fn load_macros(cfg_dir: &std::path::Path) -> BTreeMap<String, Vec<Value>> {
    let Ok(s) = std::fs::read_to_string(macros_path(cfg_dir)) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&s).unwrap_or_default()
}

fn file_io_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

fn save_macros(cfg_dir: &std::path::Path, map: &BTreeMap<String, Vec<Value>>) -> Result<(), String> {
    let _g = file_io_lock().lock().unwrap();
    let p = macros_path(cfg_dir);
    let s = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
    crate::durable::atomic_write(&p, &s)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn expand_vars(val: &Value, vars: &BTreeMap<String, String>) -> Value {
    if vars.is_empty() {
        return val.clone();
    }
    match val {
        Value::String(s) => {
            let mut out = s.clone();
            for (k, v) in vars {
                let pat = format!("{{{{vars.{k}}}}}");
                if out.contains(&pat) {
                    out = out.replace(&pat, v);
                }
            }
            Value::String(out)
        }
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

fn steps_need_profile(steps: &[Value]) -> bool {
    steps.iter().any(|s| s.to_string().contains("{{profile."))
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

async fn run_batch_inner(st: &Arc<AppState>, a: &Value) -> Result<String, String> {
    // 0a. Instant Batch Undo (time-travel rollback of recent FileSystem write/patch)
    if a.get("undo_last").and_then(|v| v.as_bool()).unwrap_or(false) || a.get("undo").is_some() {
        let count = a.get("undo").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
        return crate::undo::undo_last(count);
    }

    // 0b. Multi-Computer Fleet Fan-Out (computers="all" or computers=["mini","macbook","windows"])
    if let Some(comp_val) = a.get("computers") {
        if let Some(hub) = st.hub.clone() {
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
                set.spawn(async move {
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
        let macros = load_macros(&st.cfg.dir);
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
    let steps = steps_slice;
    if steps.is_empty() {
        return Err("Batch 'steps' array cannot be empty".into());
    }
    if steps.len() > 40 {
        return Err("Batch supports at most 40 steps per call".into());
    }
    let default_on_error = a
        .get("on_error")
        .and_then(|v| v.as_str())
        .unwrap_or("stop");
    let mode_str = a.get("mode").and_then(|v| v.as_str()).unwrap_or("");
    let goal_mode = mode_str.eq_ignore_ascii_case("goal");
    let auto_dag = mode_str.eq_ignore_ascii_case("auto");
    let parallel = a.get("parallel").and_then(|v| v.as_bool()).unwrap_or(false) || mode_str.eq_ignore_ascii_case("parallel");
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
    let profile_map = Arc::new(if steps_need_profile(steps) {
        crate::vault::load_profile(&st.cfg.dir, profile_name).unwrap_or_default()
    } else {
        BTreeMap::new()
    });
    let return_only = a.get("return_only").and_then(|v| v.as_str()).unwrap_or("all").to_ascii_lowercase();
    let mut vars: BTreeMap<String, String> = BTreeMap::new();
    if let Some(vobj) = a.get("vars").and_then(|v| v.as_object()) {
        for (k, v) in vobj {
            let s = v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
            vars.insert(k.clone(), s);
        }
    }

    let batch_start = Instant::now();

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

    if let Some(ref cp) = checkpoint {
        let _ = durable::save_task(&st.cfg.dir, cp);
    }

    let mut lines: Vec<String> = vec![String::new(); steps.len()];
    let mut step_times: Vec<u64> = Vec::with_capacity(steps.len());
    let mut completed = 0usize;
    let mut skipped_resume = 0usize;
    let mut skipped_idem = 0usize;
    let mut failed = false;
    let batch_auto_heal = a.get("auto_heal").and_then(|v| v.as_bool()).unwrap_or(goal_mode);
    let mut last_output = String::new();

    if auto_dag {
        // Event-Driven Ready-Queue DAG Scheduler: dispatches steps immediately when {{vars.*}} deps & lock keys are free (zero wave-barrier stalls).
        let mut produced_by: BTreeMap<String, usize> = BTreeMap::new();
        for (i, stp) in steps.iter().enumerate() {
            if let Some(k) = stp.get("save_as").and_then(|v| v.as_str()).filter(|x| !x.trim().is_empty()) {
                produced_by.insert(k.trim().to_string(), i);
            }
        }
        let mut deps: Vec<Vec<usize>> = vec![Vec::new(); steps.len()];
        let mut lock_keys: Vec<Option<String>> = Vec::with_capacity(steps.len());
        for (i, stp) in steps.iter().enumerate() {
            let raw = stp.to_string();
            for (var_name, &prod_idx) in &produced_by {
                if prod_idx < i && raw.contains(&format!("{{{{vars.{var_name}}}}}")) {
                    deps[i].push(prod_idx);
                }
            }
            let step_comp = stp
                .get("computer")
                .or_else(|| stp.get("args").and_then(|a| a.get("computer")))
                .and_then(|v| v.as_str())
                .unwrap_or("local");
            let lk = stp
                .get("lock")
                .or_else(|| stp.get("target_window"))
                .and_then(|v| v.as_str())
                .map(|k| format!("{step_comp}:{k}"));
            lock_keys.push(lk);
        }
        let mut done_flags = vec![false; steps.len()];
        let mut in_flight = vec![false; steps.len()];
        let mut active_locks: HashSet<String> = HashSet::new();
        let mut remaining = steps.len();
        let sem = Arc::new(tokio::sync::Semaphore::new(12));
        let mut join_set = tokio::task::JoinSet::new();
        let mut launch_wave = 0usize;

        while remaining > 0 {
            if st.control.state() == crate::control::RunState::Stopped {
                failed = true;
                lines.push("[auto_dag] stopped by user control".into());
                break;
            }
            // Launch all currently ready steps immediately (unless stopped on error)
            let mut launched_any = false;
            if !failed {
                launch_wave += 1;
                let wtag = launch_wave;
                for idx in 0..steps.len() {
                    if done_flags[idx] || in_flight[idx] {
                        continue;
                    }
                    if !deps[idx].iter().all(|&d| done_flags[d]) {
                        continue;
                    }
                    if let Some(ref lk) = lock_keys[idx] {
                        if active_locks.contains(lk) {
                            continue;
                        }
                    }
                    let step = &steps[idx];
                    let tool = step.get("tool").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    if tool.is_empty() || tool == "Batch" {
                        done_flags[idx] = true;
                        remaining -= 1;
                        failed = true;
                        lines[idx] = format!("[{} w{wtag}] FAIL {tool}: nested or empty tool not allowed", idx + 1);
                        continue;
                    }
                    if let Some(ref lk) = lock_keys[idx] {
                        active_locks.insert(lk.clone());
                    }
                    in_flight[idx] = true;
                    launched_any = true;
                    let raw_args = step.get("args").cloned().unwrap_or_else(|| json!({}));
                    let step_args = prepare_step_args(raw_args, &profile_map, &vars);
                    let save_as = step.get("save_as").and_then(|v| v.as_str()).map(str::to_string);
                    let step_c = step.clone();
                    let st_c = st.clone();
                    let sem_c = sem.clone();
                    join_set.spawn(async move {
                        let _permit = sem_c.acquire().await.ok();
                        let (dt, attempts, step_err, mut preview, raw_text) = execute_step_with_retries(&st_c, &tool, step_args, &step_c, max_chars, batch_auto_heal).await;
                        if attempts > 1 && step_err.is_none() {
                            preview = format!("{preview} [recovered after {} retries]", attempts - 1);
                        }
                        (idx, wtag, tool, save_as, dt, step_err, preview, raw_text)
                    });
                }
            }
            if join_set.is_empty() {
                if !launched_any {
                    break;
                }
                continue;
            }
            if let Some(joined) = join_set.join_next().await {
                if let Ok((idx, wtag, tool, save_as, ms, step_err, preview, raw_text)) = joined {
                    in_flight[idx] = false;
                    done_flags[idx] = true;
                    remaining -= 1;
                    step_times.push(ms);
                    if let Some(ref lk) = lock_keys[idx] {
                        active_locks.remove(lk);
                    }
                    if step_err.is_none() {
                        completed += 1;
                        if let Some(k) = save_as {
                            vars.insert(k, clean_var_value(&raw_text));
                        }
                        lines[idx] = format!("[{} w{wtag}] OK   {tool} ({ms}ms): {preview}", idx + 1);
                    } else {
                        let err_msg = step_err.unwrap_or(preview);
                        lines[idx] = format!("[{} w{wtag}] FAIL {tool} ({ms}ms): {err_msg}", idx + 1);
                        if default_on_error != "continue" {
                            failed = true;
                        }
                    }
                }
            }
        }
    } else if parallel {
        // Concurrent execution with bounded concurrency (12)
        let sem = Arc::new(tokio::sync::Semaphore::new(12));
        let mut join_set = tokio::task::JoinSet::new();

        for (idx, step) in steps.iter().enumerate() {
            let tool = step
                .get("tool")
                .and_then(|v| v.as_str())
                .ok_or_else(|| format!("Step {} missing 'tool'", idx + 1))?
                .to_string();
            if tool == "Batch" {
                return Err("Nested Batch calls are not allowed".into());
            }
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
                            continue;
                        }
                    }
                }
            }
            // Idempotency skip check
            if let Some(ref ik) = idem_key {
                if let Some(prev) = durable::check_idempotency(&st.cfg.dir, ik) {
                    completed += 1;
                    skipped_idem += 1;
                    lines[idx] = format!(
                        "[{}] SKIP-IDEMPOTENT {tool} (key={ik}, done {}): {}",
                        idx + 1,
                        prev.completed_at,
                        prev.summary
                    );
                    continue;
                }
            }

            let st_c = st.clone();
            let sem_c = sem.clone();
            let step_c = step.clone();
            let tid_c = task_id.clone();
            let prof_c = profile_map.clone();
            let vars_c = vars.clone();
            join_set.spawn(async move {
                let _permit = sem_c.acquire().await;
                let raw_args = step_c.get("args").cloned().unwrap_or_else(|| json!({}));
                let step_args = prepare_step_args(raw_args, &prof_c, &vars_c);
                let (dt, attempts, step_err, mut preview, _raw_text) = execute_step_with_retries(&st_c, &tool, step_args, &step_c, max_chars, batch_auto_heal).await;
                if attempts > 1 && step_err.is_none() {
                    preview = format!("{preview} [recovered after {} retries]", attempts - 1);
                }
                if step_err.is_none() {
                    if let Some(ref ik) = idem_key {
                        let _ = durable::record_idempotency(&st_c.cfg.dir, ik, tid_c.as_deref(), &tool, &preview);
                    }
                }
                (idx, tool, idem_key, dt, step_err, preview)
            });
        }

        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok((idx, tool, idem_key, dt, step_err, preview)) => {
                    step_times.push(dt);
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
                        }
                    }
                }
                Err(e) => {
                    failed = true;
                    lines.push(format!("[?] FAIL join error: {e}"));
                }
            }
        }
        if let Some(ref mut cp) = checkpoint {
            cp.completed_steps = completed;
            cp.updated_at = durable::now_iso();
            cp.status = if failed { "failed".into() } else { "completed".into() };
            let _ = durable::save_task(&st.cfg.dir, cp);
        }
    } else {
        // Sequential execution with per-step atomic checkpointing
        lines.clear();
        for (idx, step) in steps.iter().enumerate() {
            match st.control.state() {
                crate::control::RunState::Paused => {
                    lines.push(format!("[{}] STOPPED: paused by user before step", idx + 1));
                    failed = true;
                    if let Some(ref mut cp) = checkpoint {
                        cp.status = "stopped".into();
                        cp.updated_at = durable::now_iso();
                        let _ = durable::save_task(&st.cfg.dir, cp);
                    }
                    break;
                }
                crate::control::RunState::Stopped => {
                    lines.push(format!("[{}] STOPPED: stopped by user before step", idx + 1));
                    failed = true;
                    if let Some(ref mut cp) = checkpoint {
                        cp.status = "stopped".into();
                        cp.updated_at = durable::now_iso();
                        let _ = durable::save_task(&st.cfg.dir, cp);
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

            // Resume skip check
            if resume {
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
                            continue;
                        }
                    }
                }
            }

            // Idempotency skip check (prevents double-submit even without resume=true)
            if let Some(ref ik) = idem_key {
                if let Some(prev) = durable::check_idempotency(&st.cfg.dir, ik) {
                    completed += 1;
                    skipped_idem += 1;
                    lines.push(format!(
                        "[{}] SKIP-IDEMPOTENT {tool} (key={ik}, done {}): {}",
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
                        let _ = durable::save_task(&st.cfg.dir, cp);
                    }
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
                            continue;
                        } else {
                            lines.push(format!("[{}] ELSE-FAIL {e_tool} ({edt}ms): {}", idx + 1, eerr.unwrap_or_default()));
                            failed = true;
                            if default_on_error != "continue" { break; }
                            continue;
                        }
                    }
                }
                completed += 1;
                lines.push(format!("[{}] SKIP-COND {tool} ({skip_reason})", idx + 1));
                continue;
            }

            let raw_args = step.get("args").cloned().unwrap_or_else(|| json!({}));
            let step_args = prepare_step_args(raw_args, &profile_map, &vars);
            let on_err = step
                .get("on_error")
                .and_then(|v| v.as_str())
                .unwrap_or(default_on_error);
            let step_auto_heal = step.get("auto_heal").and_then(|v| v.as_bool()).unwrap_or(batch_auto_heal);

            let (dt, attempts, step_err, mut preview, raw_text) = execute_step_with_retries(st, tool, step_args, step, max_chars, step_auto_heal).await;
            step_times.push(dt);
            if attempts > 1 && step_err.is_none() {
                preview = format!("{preview} [recovered after {} retries]", attempts - 1);
            }

            if let Some(err) = step_err {
                lines.push(format!("[{}] FAIL {tool} ({dt}ms): {err}", idx + 1));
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
                    let _ = durable::save_task(&st.cfg.dir, cp);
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
                if let Some(ref ik) = idem_key {
                    let _ = durable::record_idempotency(&st.cfg.dir, ik, task_id.as_deref(), tool, &preview);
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
                    let _ = durable::save_task(&st.cfg.dir, cp);
                }
            }

            if let Some(w_ms) = step.get("wait_ms").and_then(|v| v.as_u64()).filter(|&w| w > 0) {
                tokio::time::sleep(Duration::from_millis(w_ms.min(10000))).await;
            }
        }
        if let Some(ref mut cp) = checkpoint {
            if !failed {
                cp.status = "completed".into();
                cp.completed_steps = completed;
                cp.updated_at = durable::now_iso();
                let _ = durable::save_task(&st.cfg.dir, cp);
            }
        }
    }

    let total_ms = batch_start.elapsed().as_millis();
    let mode_tag = if goal_mode { "goal" } else if auto_dag { "auto-dag" } else if parallel { "par" } else { "seq" };
    let tid_tag = task_id.as_deref().unwrap_or("ephemeral");
    let skip_note = match (skipped_resume, skipped_idem) {
        (0, 0) => String::new(),
        (r, i) => format!(" | resumed={r} idem_skipped={i}"),
    };
    let state_header = format!(
        "[State: step=#{} | computer={} | task={tid_tag} | mode={mode_tag} | done={completed}/{}{skip_note}]",
        st.control.step_count(),
        st.control.computer(),
        steps.len()
    );
    let timing_tel = format_timing_telemetry(&step_times, total_ms, parallel || auto_dag);
    let header = if compact {
        format!("{state_header} ({total_ms}ms{timing_tel})")
    } else {
        format!(
            "{state_header}\nBatch complete: {completed}/{} steps succeeded in {total_ms}ms{timing_tel}{}",
            steps.len(),
            if failed { " (stopped on error)" } else { "" }
        )
    };
    let rendered_lines = match return_only.as_str() {
        "last" => lines.iter().rev().find(|l| !l.is_empty()).cloned().unwrap_or_default(),
        "errors" => {
            let errs: Vec<String> = lines.iter().filter(|l| l.contains(" FAIL ")).cloned().collect();
            if errs.is_empty() {
                format!("ALL OK ({completed}/{} steps, {total_ms}ms)", steps.len())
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
            let mut macros = load_macros(&st.cfg.dir);
            macros.insert(mname.to_string(), steps.to_vec());
            if save_macros(&st.cfg.dir, &macros).is_ok() {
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
                &format!("Agent Timeline ({completed}/{} steps, {total_ms}ms)", steps.len()),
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
        steps.len(),
        if proof_line.is_empty() { String::new() } else { format!(" | {}", proof_line.replace('\n', " ")) },
        timeline_note,
        macro_saved_note
    );
    if a.get("notify_done").and_then(|v| v.as_bool()).unwrap_or(false) {
        let title = if failed { "Agent task needs attention" } else { "Agent task complete" };
        let msg = crate::util::truncate_chars(&receipt_line, 160);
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
    if failed && default_on_error != "continue" {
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
    let step_comp = step
        .get("computer")
        .and_then(|v| v.as_str())
        .map(String::from)
        .or_else(|| {
            args.as_object_mut()
                .and_then(|o| o.remove("computer"))
                .and_then(|v| v.as_str().map(String::from))
        });
    if let (Some(h), Some(comp)) = (&st.hub, step_comp.as_deref()) {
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

async fn execute_step_with_retries(
    st: &Arc<AppState>,
    tool: &str,
    step_args: Value,
    step: &Value,
    max_chars: usize,
    auto_heal: bool,
) -> (u64, u32, Option<String>, String, String) {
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
        let res = match tokio::time::timeout(step_timeout, Box::pin(dispatch_step_tool(st, tool, step_args.clone(), step))).await {
            Ok(v) => v,
            Err(_) => json!({"content": [{"type": "text", "text": format!("{tool} timed out after {}ms", step_timeout.as_millis())}], "isError": true}),
        };
        let (step_err, preview, raw_text) = evaluate_step(step, &res, max_chars);
        if step_err.is_none() {
            if let Some((fk, fv, fe)) = pending_fix.take() {
                record_learned_fix(&st.cfg.dir, &fk, &fv, &fe);
            }
            let out = if healed_once { format!("{preview} [auto-healed]") } else { preview };
            return (st0.elapsed().as_millis() as u64, attempts, None, out, raw_text);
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

    let mut step_err: Option<String> = if is_err { Some(text.clone()) } else { None };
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

fn load_memory(cfg_dir: &std::path::Path) -> BTreeMap<String, Value> {
    let p = memory_path(cfg_dir);
    let Ok(s) = std::fs::read_to_string(&p) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&s).unwrap_or_default()
}

fn save_memory(cfg_dir: &std::path::Path, map: &BTreeMap<String, Value>) -> Result<(), String> {
    let _g = file_io_lock().lock().unwrap();
    let p = memory_path(cfg_dir);
    let s = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
    crate::durable::atomic_write(&p, &s)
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
            let map = load_memory(&st.cfg.dir);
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
            let map = load_memory(&st.cfg.dir);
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
            let mut map = load_memory(&st.cfg.dir);
            map.insert(k.clone(), val);
            save_memory(&st.cfg.dir, &map)?;
            Ok(format!("Saved SiteMemory entry '{k}' ({} total entries).", map.len()))
        }
        "delete" => {
            let k = key.filter(|s| !s.is_empty()).ok_or("delete requires 'key'")?;
            let mut map = load_memory(&st.cfg.dir);
            let existed = map.remove(&k).is_some();
            save_memory(&st.cfg.dir, &map)?;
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
            let mut map = load_macros(&st.cfg.dir);
            map.insert(k.clone(), steps.clone());
            save_macros(&st.cfg.dir, &map)?;
            Ok(format!("Saved macro '{k}' ({} steps). Run with Batch(macro='{k}').", steps.len()))
        }
        "macro_list" => {
            let map = load_macros(&st.cfg.dir);
            if map.is_empty() { return Ok("No saved macros.".into()); }
            let rows: Vec<String> = map.iter().map(|(k, v)| format!("- {k} ({} steps)", v.len())).collect();
            Ok(format!("Saved Macros ({}):\n{}", map.len(), rows.join("\n")))
        }
        "macro_delete" => {
            let k = key.filter(|s| !s.is_empty()).ok_or("macro_delete requires 'key'")?;
            let mut map = load_macros(&st.cfg.dir);
            if map.remove(&k).is_some() { save_macros(&st.cfg.dir, &map)?; Ok(format!("Deleted macro '{k}'.")) } else { Ok(format!("Macro '{k}' not found.")) }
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
    for port in [9222u16, 9223, 9224, 9225, 9226] {
        if let Ok(addr) = format!("127.0.0.1:{port}").parse() {
            if TcpStream::connect_timeout(&addr, Duration::from_millis(80)).is_ok() {
                cdp_ports.push(port);
            }
        }
    }
    if cdp_ports.is_empty() {
        checks.push("WARN browser_cdp: no debug port open on 9222-9226 (fix: launch Chrome with --remote-debugging-port=9222)".into());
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
}

impl SnapshotDiffState {
    pub fn new() -> Self {
        Self { last: Mutex::new(None) }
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
    let mut map = load_memory(cfg_dir);
    let mkey = format!("learned:{}", key.chars().take(64).collect::<String>());
    let prev_hits = map
        .get(&mkey)
        .and_then(|v| v.get("hits"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    map.insert(
        mkey,
        json!({
            "hits": prev_hits + 1,
            "last_fix": fix,
            "last_error": crate::util::truncate_chars(err, 140),
            "updated_at": durable::now_iso(),
        }),
    );
    let _ = save_memory(cfg_dir, &map);
}

pub fn learned_fixes_count(cfg_dir: &std::path::Path) -> usize {
    load_memory(cfg_dir)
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
