//! Persistent connector-side autonomous scheduler (`schedules.json`, 0600 on Unix).
//! Lets agents and users register recurring workflows (`steps` or `command`) that keep running
//! natively inside the Rust connector without needing an active chat or user reply.
//! Exposed via `SiteMemory` actions (`schedule_add`, `schedule_list`, `schedule_delete`, `schedule_run`)
//! so the 24-tool MCP surface stays 100% frozen with zero schema churn.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::AppState;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduledJob {
    pub id: String,
    pub interval_secs: u64,
    pub steps: Vec<Value>,
    pub enabled: bool,
    pub run_count: u64,
    pub last_run_epoch: u64,
    pub last_run_at: Option<String>,
    pub last_status: Option<String>,
    pub last_preview: Option<String>,
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn schedules_path(cfg_dir: &Path) -> PathBuf {
    cfg_dir.join("schedules.json")
}

pub fn load_schedules(cfg_dir: &Path) -> BTreeMap<String, ScheduledJob> {
    let p = schedules_path(cfg_dir);
    let Ok(s) = std::fs::read_to_string(&p) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&s).unwrap_or_default()
}

pub fn save_schedules(cfg_dir: &Path, map: &BTreeMap<String, ScheduledJob>) -> Result<(), String> {
    let p = schedules_path(cfg_dir);
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let s = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&p)
            .map_err(|e| format!("open {}: {e}", p.display()))?;
        f.write_all(s.as_bytes())
            .map_err(|e| format!("write {}: {e}", p.display()))?;
    }
    #[cfg(not(unix))]
    std::fs::write(&p, s).map_err(|e| format!("write {}: {e}", p.display()))?;
    Ok(())
}

pub fn add_schedule(cfg_dir: &Path, a: &Value) -> Result<String, String> {
    let raw_id = a
        .get("key")
        .or_else(|| a.get("id"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("schedule_add requires 'key' (or 'id')")?;
    let id = crate::durable::sanitize_id(raw_id);
    let interval_secs = a
        .get("interval_secs")
        .and_then(|v| v.as_u64())
        .unwrap_or(300)
        .clamp(15, 86_400);
    let enabled = a.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);

    let steps: Vec<Value> = if let Some(arr) = a.get("steps").and_then(|v| v.as_array()) {
        arr.clone()
    } else if let Some(val) = a.get("value").and_then(|v| v.as_array()) {
        val.clone()
    } else if let Some(cmd) = a.get("command").and_then(|v| v.as_str()) {
        vec![json!({"tool": "PowerShell", "args": {"command": cmd}})]
    } else {
        return Err("schedule_add requires 'steps' (Batch array), 'value' (array), or 'command' (shell string)".into());
    };
    if steps.is_empty() || steps.len() > 20 {
        return Err("schedule_add requires 1..=20 steps".into());
    }

    let mut map = load_schedules(cfg_dir);
    if map.len() >= 32 && !map.contains_key(&id) {
        return Err("Maximum of 32 scheduled jobs reached; delete an old schedule first".into());
    }
    let job = ScheduledJob {
        id: id.clone(),
        interval_secs,
        steps,
        enabled,
        run_count: 0,
        last_run_epoch: 0,
        last_run_at: None,
        last_status: Some("scheduled".into()),
        last_preview: None,
    };
    map.insert(id.clone(), job);
    save_schedules(cfg_dir, &map)?;
    Ok(format!(
        "Scheduled job '{id}' saved (every {interval_secs}s, enabled={enabled}, persists across restarts)."
    ))
}

pub fn list_schedules(cfg_dir: &Path) -> String {
    let map = load_schedules(cfg_dir);
    if map.is_empty() {
        return "No scheduled jobs configured.".into();
    }
    let lines: Vec<String> = map
        .values()
        .map(|j| {
            format!(
                "- {} [{}] every {}s | runs={} | last={} ({}) | {}",
                j.id,
                if j.enabled { "ON" } else { "OFF" },
                j.interval_secs,
                j.run_count,
                j.last_run_at.as_deref().unwrap_or("never"),
                j.last_status.as_deref().unwrap_or("-"),
                crate::util::truncate_chars(j.last_preview.as_deref().unwrap_or(""), 90)
            )
        })
        .collect();
    format!("Scheduled Jobs ({}):\n{}", map.len(), lines.join("\n"))
}

pub fn delete_schedule(cfg_dir: &Path, a: &Value) -> Result<String, String> {
    let raw_id = a
        .get("key")
        .or_else(|| a.get("id"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("schedule_delete requires 'key' (or 'id')")?;
    let id = crate::durable::sanitize_id(raw_id);
    let mut map = load_schedules(cfg_dir);
    if map.remove(&id).is_some() {
        save_schedules(cfg_dir, &map)?;
        Ok(format!("Deleted scheduled job '{id}'."))
    } else {
        Ok(format!("Scheduled job '{id}' not found."))
    }
}

pub async fn run_schedule_now(st: &Arc<AppState>, id: &str) -> Result<String, String> {
    let clean = crate::durable::sanitize_id(id);
    let job = {
        let map = load_schedules(&st.cfg.dir);
        map.get(&clean)
            .cloned()
            .ok_or_else(|| format!("Scheduled job '{clean}' not found (hint: use SiteMemory action='schedule_list')"))?
    };
    let batch_args = json!({
        "steps": job.steps,
        "compact": true,
        "return_only": "last",
    });
    let res = crate::agent::run_batch(st, &batch_args).await;
    let (status, preview) = match &res {
        Ok(txt) => ("ok".to_string(), crate::util::truncate_chars(txt, 240)),
        Err(err) => ("err".to_string(), crate::util::truncate_chars(err, 240)),
    };
    let mut map = load_schedules(&st.cfg.dir);
    if let Some(j) = map.get_mut(&clean) {
        j.run_count += 1;
        j.last_run_epoch = now_epoch();
        j.last_run_at = Some(crate::durable::now_iso());
        j.last_status = Some(status.clone());
        j.last_preview = Some(preview.clone());
        let _ = save_schedules(&st.cfg.dir, &map);
    }
    res.map(|txt| format!("[schedule={clean} status={status}]\n{txt}"))
}

/// Spawns the lightweight background scheduler ticker (checks every 5s).
pub fn start_background_loop(st: Arc<AppState>) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if st.control.state() != crate::control::RunState::Running {
                continue;
            }
            let now = now_epoch();
            let due_ids: Vec<String> = load_schedules(&st.cfg.dir)
                .values()
                .filter(|j| j.enabled && now.saturating_sub(j.last_run_epoch) >= j.interval_secs)
                .map(|j| j.id.clone())
                .collect();
            for id in due_ids {
                let _ = run_schedule_now(&st, &id).await;
            }
        }
    });
}
