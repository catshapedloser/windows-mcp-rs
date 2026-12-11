//! Agent-level power tools:
//! - `Batch`: execute multi-step plans server-side in one MCP round-trip with read-back verification
//! - `SiteMemory`: persistent per-site/per-app quirk memory across long unattended sessions
//! - `SnapshotDiff`: incremental snapshot diffing to cut token payload on repeated polls
//! All logic here is 100% platform-independent so Windows and macOS share it directly.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::AppState;

/// Executes a list of tool calls server-side in one round-trip with optional per-step verification.
pub async fn run_batch(st: &Arc<AppState>, a: &Value) -> Result<String, String> {
    let steps = a
        .get("steps")
        .and_then(|v| v.as_array())
        .ok_or("Batch requires 'steps' (non-empty array of {tool, args, verify_contains?, verify_not_contains?, wait_ms?, on_error?})")?;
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

    let batch_start = Instant::now();
    let mut lines = Vec::new();
    let mut completed = 0usize;
    let mut failed = false;

    for (idx, step) in steps.iter().enumerate() {
        // Respect live Pause/Stop between steps
        match st.control.state() {
            crate::control::RunState::Paused => {
                lines.push(format!("[{}] STOPPED: paused by user before step", idx + 1));
                failed = true;
                break;
            }
            crate::control::RunState::Stopped => {
                lines.push(format!("[{}] STOPPED: stopped by user before step", idx + 1));
                failed = true;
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
        let step_args = step.get("args").cloned().unwrap_or_else(|| json!({}));
        let on_err = step
            .get("on_error")
            .and_then(|v| v.as_str())
            .unwrap_or(default_on_error);

        let st0 = Instant::now();
        let res = Box::pin(crate::tools::call(st, tool, step_args)).await;
        let dt = st0.elapsed().as_millis();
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
        if let Some(err) = step_err {
            lines.push(format!("[{}] FAIL {tool} ({dt}ms): {err}", idx + 1));
            failed = true;
            if on_err != "continue" {
                break;
            }
        } else {
            completed += 1;
            lines.push(format!("[{}] OK   {tool} ({dt}ms): {preview}", idx + 1));
        }

        if let Some(w_ms) = step.get("wait_ms").and_then(|v| v.as_u64()) {
            tokio::time::sleep(Duration::from_millis(w_ms.min(10000))).await;
        }
    }

    let total_ms = batch_start.elapsed().as_millis();
    let header = format!(
        "Batch complete: {completed}/{} steps succeeded in {total_ms}ms{}",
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

static MEM_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Called once at startup: SiteMemory lives next to the server's config.toml.
pub fn set_memory_dir(dir: PathBuf) {
    let _ = MEM_DIR.set(dir);
}

fn memory_path() -> PathBuf {
    MEM_DIR.get().cloned().unwrap_or_else(crate::config::config_dir).join("site_memory.json")
}

fn load_memory() -> BTreeMap<String, Value> {
    let p = memory_path();
    let Ok(s) = std::fs::read_to_string(&p) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&s).unwrap_or_default()
}

fn save_memory(map: &BTreeMap<String, Value>) -> Result<(), String> {
    let p = memory_path();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let s = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
    std::fs::write(&p, s).map_err(|e| format!("write {}: {e}", p.display()))
}

/// Persistent per-site / per-app memory tool (`get`, `set`, `list`, `delete`).
pub fn run_site_memory(a: &Value) -> Result<String, String> {
    let action = a
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("list")
        .to_lowercase();
    let key = a.get("key").and_then(|v| v.as_str()).map(|s| s.trim().to_string());

    match action.as_str() {
        "list" => {
            let map = load_memory();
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
            let map = load_memory();
            match map.get(&k) {
                Some(v) => Ok(format!("{k}: {}", serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string()))),
                None => Ok(format!("No SiteMemory entry found for '{k}'.")),
            }
        }
        "set" => {
            let k = key.filter(|s| !s.is_empty()).ok_or("set requires 'key'")?;
            let val = a.get("value").cloned().ok_or("set requires 'value'")?;
            let mut map = load_memory();
            map.insert(k.clone(), val);
            save_memory(&map)?;
            Ok(format!("Saved SiteMemory entry '{k}' ({} total entries).", map.len()))
        }
        "delete" => {
            let k = key.filter(|s| !s.is_empty()).ok_or("delete requires 'key'")?;
            let mut map = load_memory();
            let existed = map.remove(&k).is_some();
            save_memory(&map)?;
            Ok(if existed {
                format!("Deleted SiteMemory entry '{k}'.")
            } else {
                format!("No SiteMemory entry '{k}' to delete.")
            })
        }
        other => Err(format!("Unknown SiteMemory action '{other}'. Supported: list, get, set, delete")),
    }
}

/// Computes an incremental line-based diff against the previous snapshot text.
pub struct SnapshotDiffState {
    last: Mutex<Option<String>>,
}

impl SnapshotDiffState {
    pub fn new() -> Self {
        Self { last: Mutex::new(None) }
    }

    pub fn update_and_diff(&self, full_text: &str, diff_mode: bool) -> String {
        let mut guard = self.last.lock().unwrap();
        let prev = guard.replace(full_text.to_string());
        if !diff_mode {
            return full_text.to_string();
        }
        let Some(old) = prev else {
            return format!("[Snapshot diff: no prior baseline, returning full snapshot]\n{full_text}");
        };
        let old_set: HashSet<&str> = old.lines().collect();
        let new_set: HashSet<&str> = full_text.lines().collect();
        let added: Vec<&str> = full_text.lines().filter(|l| !old_set.contains(l)).collect();
        let removed: Vec<&str> = old.lines().filter(|l| !new_set.contains(l)).collect();
        if added.is_empty() && removed.is_empty() {
            return "[Snapshot diff: unchanged since last Snapshot]".into();
        }
        let mut out = format!(
            "[Snapshot diff: +{} added/changed, -{} removed (saved {}% vs full {} chars)]\n",
            added.len(),
            removed.len(),
            100usize.saturating_sub((added.iter().map(|s| s.len() + 2).sum::<usize>() * 100) / full_text.len().max(1)),
            full_text.len()
        );
        for l in added.iter().take(120) {
            out.push_str("+ ");
            out.push_str(l);
            out.push('\n');
        }
        for l in removed.iter().take(40) {
            out.push_str("- ");
            out.push_str(l);
            out.push('\n');
        }
        out
    }
}
