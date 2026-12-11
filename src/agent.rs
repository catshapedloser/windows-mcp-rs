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

async fn run_batch_inner(st: &Arc<AppState>, a: &Value) -> Result<String, String> {
    let steps = a
        .get("steps")
        .and_then(|v| v.as_array())
        .ok_or("Batch requires 'steps' (non-empty array of {tool, args, verify_contains?, verify_not_contains?, wait_ms?, on_error?, idempotency_key?})")?;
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
    let parallel = a.get("parallel").and_then(|v| v.as_bool()).unwrap_or(false);
    let task_id = a
        .get("task_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let resume = a.get("resume").and_then(|v| v.as_bool()).unwrap_or(false);
    let profile_name = a.get("profile").and_then(|v| v.as_str()).unwrap_or("default");
    let profile_map = Arc::new(crate::vault::load_profile(&st.cfg.dir, profile_name).unwrap_or_default());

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
    let mut completed = 0usize;
    let mut skipped_resume = 0usize;
    let mut skipped_idem = 0usize;
    let mut failed = false;

    if parallel {
        // Concurrent execution with bounded concurrency (8)
        let sem = Arc::new(tokio::sync::Semaphore::new(8));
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
            join_set.spawn(async move {
                let _permit = sem_c.acquire().await;
                let raw_args = step_c.get("args").cloned().unwrap_or_else(|| json!({}));
                let step_args = crate::vault::expand_templates(&raw_args, &prof_c);
                let st0 = Instant::now();
                let res = Box::pin(crate::tools::call(&st_c, &tool, step_args)).await;
                let dt = st0.elapsed().as_millis() as u64;
                let (step_err, preview) = evaluate_step(&step_c, &res);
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

            let raw_args = step.get("args").cloned().unwrap_or_else(|| json!({}));
            let step_args = crate::vault::expand_templates(&raw_args, &profile_map);
            let on_err = step
                .get("on_error")
                .and_then(|v| v.as_str())
                .unwrap_or(default_on_error);

            let st0 = Instant::now();
            let res = Box::pin(crate::tools::call(st, tool, step_args)).await;
            let dt = st0.elapsed().as_millis() as u64;
            let (step_err, preview) = evaluate_step(step, &res);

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

            if let Some(w_ms) = step.get("wait_ms").and_then(|v| v.as_u64()) {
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
    let mode_tag = if parallel { "par" } else { "seq" };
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
    let header = format!(
        "{state_header}\nBatch complete: {completed}/{} steps succeeded in {total_ms}ms{}",
        steps.len(),
        if failed { " (stopped on error)" } else { "" }
    );
    let body = format!("{header}\n{}", lines.join("\n"));
    if failed && default_on_error != "continue" {
        Err(body)
    } else {
        Ok(body)
    }
}

fn evaluate_step(step: &Value, res: &Value) -> (Option<String>, String) {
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
    let preview = crate::util::truncate_chars(&text.replace('\n', " | "), 220);
    (step_err, preview)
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
    let p = memory_path(cfg_dir);
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let s = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
    std::fs::write(&p, s).map_err(|e| format!("write {}: {e}", p.display()))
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
            let out: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("- {k}: {}", crate::util::truncate_chars(&v.to_string(), 140)))
                .collect();
            Ok(format!("SiteMemory ({} entries):\n{}", map.len(), out.join("\n")))
        }
        "get" => {
            let k = key.filter(|s| !s.is_empty()).ok_or("get requires 'key'")?;
            let map = load_memory(&st.cfg.dir);
            match map.get(&k) {
                Some(v) => Ok(format!("{k}: {}", serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string()))),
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
        other => Err(format!(
            "Unknown SiteMemory action '{other}'. Supported: list, get, set, delete, ledger, history, selftest, profile_set, profile_get, profile_list, profile_delete"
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
        let mut g = self.last.lock().unwrap();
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
