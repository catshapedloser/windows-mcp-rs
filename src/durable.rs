//! Durable task checkpointing, idempotency-key deduplication, and task ledger.
//! Built for multi-hour unattended agent runs (e.g., job-application queues):
//! - Atomic checkpoint writes (`.tmp` + rename) under `<cfg.dir>/tasks/<task_id>.json`
//! - `resume: true` skips steps already recorded as `ok` across crashes/restarts
//! - `idempotency_key` ledger (`_idempotency.json`) guarantees retries NEVER double-submit
//! - `ledger_summary()` lets an agent ask what is already done across sessions/hours

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

static IO_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StepCheckpoint {
    pub index: usize,
    pub tool: String,
    pub idempotency_key: Option<String>,
    pub status: String, // "ok" | "fail" | "skipped"
    pub duration_ms: u64,
    pub completed_at: String,
    pub summary: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskCheckpoint {
    pub task_id: String,
    pub created_at: String,
    pub updated_at: String,
    pub total_steps: usize,
    pub completed_steps: usize,
    pub status: String, // "running" | "completed" | "failed" | "stopped"
    pub steps: BTreeMap<usize, StepCheckpoint>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IdempotencyEntry {
    pub key: String,
    pub task_id: Option<String>,
    pub tool: String,
    pub completed_at: String,
    pub summary: String,
}

pub fn sanitize_id(id: &str) -> String {
    let mut out: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    while out.starts_with('_') {
        out.remove(0);
    }
    if out.is_empty() || out.eq_ignore_ascii_case("idempotency") {
        "unnamed_task".into()
    } else {
        out
    }
}

pub fn tasks_dir(cfg_dir: &Path) -> PathBuf {
    cfg_dir.join("tasks")
}

fn task_file(cfg_dir: &Path, task_id: &str) -> PathBuf {
    tasks_dir(cfg_dir).join(format!("{}.json", sanitize_id(task_id)))
}

fn idempotency_file(cfg_dir: &Path) -> PathBuf {
    tasks_dir(cfg_dir).join("_idempotency.json")
}

pub(crate) fn atomic_write(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("tmp.{}", crate::util::rand_token(6)));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("open {}: {e}", tmp.display()))?;
        f.write_all(contents.as_bytes())
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    }
    #[cfg(not(unix))]
    std::fs::write(&tmp, contents).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("rename {}: {e}", path.display())
    })
}

pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

pub fn load_task(cfg_dir: &Path, task_id: &str) -> Option<TaskCheckpoint> {
    let _g = IO_LOCK.lock().ok();
    let s = std::fs::read_to_string(task_file(cfg_dir, task_id)).ok()?;
    serde_json::from_str(&s).ok()
}

pub fn save_task(cfg_dir: &Path, cp: &TaskCheckpoint) -> Result<(), String> {
    let _g = IO_LOCK.lock().ok();
    let s = serde_json::to_string_pretty(cp).map_err(|e| e.to_string())?;
    atomic_write(&task_file(cfg_dir, &cp.task_id), &s)
}

pub fn check_idempotency(cfg_dir: &Path, key: &str) -> Option<IdempotencyEntry> {
    let _g = IO_LOCK.lock().ok();
    let s = std::fs::read_to_string(idempotency_file(cfg_dir)).ok()?;
    let map: BTreeMap<String, IdempotencyEntry> = serde_json::from_str(&s).ok()?;
    map.get(key).cloned()
}

pub fn record_idempotency(
    cfg_dir: &Path,
    key: &str,
    task_id: Option<&str>,
    tool: &str,
    summary: &str,
) -> Result<(), String> {
    let _g = IO_LOCK.lock().ok();
    let path = idempotency_file(cfg_dir);
    let mut map: BTreeMap<String, IdempotencyEntry> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    map.insert(
        key.to_string(),
        IdempotencyEntry {
            key: key.to_string(),
            task_id: task_id.map(|s| s.to_string()),
            tool: tool.to_string(),
            completed_at: now_iso(),
            summary: crate::util::truncate_chars(summary, 180),
        },
    );
    let s = serde_json::to_string_pretty(&map).map_err(|e| e.to_string())?;
    atomic_write(&path, &s)
}

pub fn clear_idempotency(cfg_dir: &Path, key: &str) -> Result<bool, String> {
    let _g = IO_LOCK.lock().ok();
    let path = idempotency_file(cfg_dir);
    let mut map: BTreeMap<String, IdempotencyEntry> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let existed = map.remove(key).is_some();
    if existed {
        let s = serde_json::to_string_pretty(&map).map_err(|e| e.to_string())?;
        atomic_write(&path, &s)?;
    }
    Ok(existed)
}

pub fn ledger_summary(cfg_dir: &Path, filter_key: Option<&str>) -> String {
    let _g = IO_LOCK.lock().ok();
    let dir = tasks_dir(cfg_dir);

    if let Some(k) = filter_key.filter(|s| !s.trim().is_empty()) {
        let k = k.trim();
        // Check exact task_id first
        if let Ok(s) = std::fs::read_to_string(task_file(cfg_dir, k)) {
            if let Ok(cp) = serde_json::from_str::<TaskCheckpoint>(&s) {
                let mut out = vec![format!(
                    "Task '{}' | status={} | done={}/{} | updated={}",
                    cp.task_id, cp.status, cp.completed_steps, cp.total_steps, cp.updated_at
                )];
                for (idx, step) in &cp.steps {
                    out.push(format!(
                        "  [{}] {} {} ({}ms{}) : {}",
                        idx + 1,
                        step.status.to_uppercase(),
                        step.tool,
                        step.duration_ms,
                        step.idempotency_key
                            .as_deref()
                            .map(|ik| format!(", key={ik}"))
                            .unwrap_or_default(),
                        step.summary
                    ));
                }
                return out.join("\n");
            }
        }
        // Check idempotency key
        if let Ok(s) = std::fs::read_to_string(idempotency_file(cfg_dir)) {
            if let Ok(map) = serde_json::from_str::<BTreeMap<String, IdempotencyEntry>>(&s) {
                if let Some(e) = map.get(k) {
                    return format!(
                        "IdempotencyKey '{}' ALREADY COMPLETED at {} (tool={}, task={}): {}",
                        e.key,
                        e.completed_at,
                        e.tool,
                        e.task_id.as_deref().unwrap_or("-"),
                        e.summary
                    );
                }
            }
        }
        return format!("No durable task or idempotency key found for '{k}'.");
    }

    let mut tasks = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().to_string();
            if !name.ends_with(".json") || name.starts_with('_') {
                continue;
            }
            if let Ok(s) = std::fs::read_to_string(ent.path()) {
                if let Ok(cp) = serde_json::from_str::<TaskCheckpoint>(&s) {
                    tasks.push(cp);
                }
            }
        }
    }
    tasks.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    let idem_count = std::fs::read_to_string(idempotency_file(cfg_dir))
        .ok()
        .and_then(|s| serde_json::from_str::<BTreeMap<String, IdempotencyEntry>>(&s).ok())
        .map(|m| m.len())
        .unwrap_or(0);

    if tasks.is_empty() && idem_count == 0 {
        return format!("Durable ledger is empty (dir={}).", dir.display());
    }
    let mut lines = vec![format!(
        "Durable Task Ledger ({} tasks, {} idempotency keys, dir={}):",
        tasks.len(),
        idem_count,
        dir.display()
    )];
    for cp in tasks.iter().take(25) {
        lines.push(format!(
            "- {} | status={} | {}/{} steps | updated={}",
            cp.task_id, cp.status, cp.completed_steps, cp.total_steps, cp.updated_at
        ));
    }
    lines.join("\n")
}
