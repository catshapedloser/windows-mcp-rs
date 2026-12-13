//! Durable task checkpointing, idempotency-key deduplication, and task ledger.
//! Built for multi-hour unattended agent runs (e.g., job-application queues):
//! - Atomic checkpoint writes (`.tmp` + rename) under `<cfg.dir>/tasks/<task_id>.json`
//! - Non-blocking coalescing `AsyncCheckpointWriter` so step loops never stall on sync disk I/O
//! - `resume: true` skips steps already recorded as `ok` across crashes/restarts
//! - `idempotency_key` ledger (`_idempotency.json`) guarantees retries NEVER double-submit
//! - `ledger_summary()` lets an agent ask what is already done across sessions/hours
//! - In-memory `Arc<RwLock<...>>` hot JSON cache (`HotJsonCache`) reloaded only on `(mtime, len)` change,
//!   with atomic write-and-swap so writers never block concurrent readers during serialization or disk I/O.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    pub mtime: Option<SystemTime>,
    pub len: u64,
}

pub(crate) fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileStamp {
        mtime: meta.modified().ok(),
        len: meta.len(),
    })
}

struct CachedEntry<T> {
    stamp: FileStamp,
    data: Arc<T>,
}

/// Thread-safe, mtime-validated in-memory JSON cache backed by `Arc<RwLock<...>>`.
///
/// - **Reads (`get_or_load`)**: check `(mtime, len)` via `stat`, take a shared `RwLock::read()`,
///   and clone the `Arc<T>` in nanoseconds with zero disk reads and zero JSON parsing on cache hit.
/// - **Writes (`write_and_swap` / `mutate_and_swap`)**: serialize only against other writers on an
///   independent `write_lock: Mutex<()>`, perform JSON serialization and atomic temp-file write+rename
///   completely outside the `RwLock`, then take a brief `RwLock::write()` solely to swap in the new `Arc<T>`.
pub(crate) struct HotJsonCache<T> {
    inner: Arc<RwLock<HashMap<PathBuf, CachedEntry<T>>>>,
    write_lock: Mutex<()>,
    #[cfg(test)]
    disk_reads: RwLock<HashMap<PathBuf, u64>>,
}

impl<T> HotJsonCache<T> {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(HashMap::new())),
            write_lock: Mutex::new(()),
            #[cfg(test)]
            disk_reads: RwLock::new(HashMap::new()),
        }
    }

    pub(crate) fn get_or_load<F>(&self, path: &Path, parse: F) -> Option<Arc<T>>
    where
        F: FnOnce(&str) -> Option<T>,
    {
        let Some(stamp) = file_stamp(path) else {
            let needs_evict = self
                .inner
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(path);
            if needs_evict {
                self.inner
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(path);
            }
            return None;
        };

        {
            let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.get(path) {
                if entry.stamp == stamp {
                    return Some(Arc::clone(&entry.data));
                }
            }
        }

        // Cache miss or external mtime/len change: read & parse completely outside any RwLock write guard.
        #[cfg(test)]
        {
            let mut dr = self.disk_reads.write().unwrap_or_else(|e| e.into_inner());
            *dr.entry(path.to_path_buf()).or_insert(0) += 1;
        }
        let raw = std::fs::read_to_string(path).ok()?;
        let parsed = parse(&raw)?;
        let arc = Arc::new(parsed);

        // Only populate cache if the file did not change mid-read (prevents poisoning with a stale snapshot).
        if file_stamp(path) == Some(stamp) {
            let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
            guard.insert(
                path.to_path_buf(),
                CachedEntry {
                    stamp,
                    data: Arc::clone(&arc),
                },
            );
        }
        Some(arc)
    }

    pub(crate) fn write_and_swap<W>(&self, path: &Path, value: T, writer_fn: W) -> Result<Arc<T>, String>
    where
        W: FnOnce(&Path, &T) -> Result<(), String>,
    {
        let _w = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        // Perform serialization and atomic disk write without holding the RwLock.
        writer_fn(path, &value)?;
        let stamp = file_stamp(path);
        let arc = Arc::new(value);
        if let Some(st) = stamp {
            let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
            guard.insert(
                path.to_path_buf(),
                CachedEntry {
                    stamp: st,
                    data: Arc::clone(&arc),
                },
            );
        }
        Ok(arc)
    }

    pub(crate) fn mutate_and_swap<P, M, W, R>(
        &self,
        path: &Path,
        parse: P,
        mutate: M,
        writer_fn: W,
    ) -> Result<R, String>
    where
        T: Clone + Default,
        P: FnOnce(&str) -> Option<T>,
        M: FnOnce(&mut T) -> (bool, R),
        W: FnOnce(&Path, &T) -> Result<(), String>,
    {
        let _w = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut working = self
            .get_or_load(path, parse)
            .map(|a| (*a).clone())
            .unwrap_or_default();
        let (changed, res) = mutate(&mut working);
        if changed {
            // Serialize and write atomically outside the RwLock so concurrent readers never block.
            writer_fn(path, &working)?;
            let stamp = file_stamp(path);
            let arc = Arc::new(working);
            if let Some(st) = stamp {
                let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
                guard.insert(
                    path.to_path_buf(),
                    CachedEntry {
                        stamp: st,
                        data: arc,
                    },
                );
            }
        }
        Ok(res)
    }

    pub(crate) fn delete_and_evict<D, R>(&self, path: &Path, delete_fn: D) -> Result<R, String>
    where
        D: FnOnce(&Path) -> Result<R, String>,
    {
        let _w = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let res = delete_fn(path)?;
        self.inner
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(path);
        Ok(res)
    }

    #[cfg(test)]
    pub(crate) fn disk_read_count_for(&self, path: &Path) -> u64 {
        self.disk_reads
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(path)
            .copied()
            .unwrap_or(0)
    }
}

fn task_cache() -> &'static HotJsonCache<TaskCheckpoint> {
    static CACHE: OnceLock<HotJsonCache<TaskCheckpoint>> = OnceLock::new();
    CACHE.get_or_init(HotJsonCache::new)
}

fn idempotency_cache() -> &'static HotJsonCache<BTreeMap<String, IdempotencyEntry>> {
    static CACHE: OnceLock<HotJsonCache<BTreeMap<String, IdempotencyEntry>>> = OnceLock::new();
    CACHE.get_or_init(HotJsonCache::new)
}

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

pub(crate) fn load_task_arc(cfg_dir: &Path, task_id: &str) -> Option<Arc<TaskCheckpoint>> {
    task_cache().get_or_load(&task_file(cfg_dir, task_id), |s| {
        serde_json::from_str(s).ok()
    })
}

pub fn load_task(cfg_dir: &Path, task_id: &str) -> Option<TaskCheckpoint> {
    load_task_arc(cfg_dir, task_id).map(|a| (*a).clone())
}

pub fn save_task(cfg_dir: &Path, cp: &TaskCheckpoint) -> Result<(), String> {
    let path = task_file(cfg_dir, &cp.task_id);
    task_cache()
        .write_and_swap(&path, cp.clone(), |p, val| {
            let s = serde_json::to_string_pretty(val).map_err(|e| e.to_string())?;
            atomic_write(p, &s)
        })
        .map(|_| ())
}

fn load_idempotency_arc(cfg_dir: &Path) -> Option<Arc<BTreeMap<String, IdempotencyEntry>>> {
    idempotency_cache().get_or_load(&idempotency_file(cfg_dir), |s| {
        serde_json::from_str(s).ok()
    })
}

fn write_task_file_compact(path: &Path, cp: &TaskCheckpoint) -> Result<(), String> {
    task_cache()
        .write_and_swap(path, cp.clone(), |p, val| {
            let s = serde_json::to_string(val).map_err(|e| e.to_string())?;
            atomic_write(p, &s)
        })
        .map(|_| ())
}

/// Non-blocking, coalescing durable checkpoint writer for multi-step Batch workflows.
///
/// Calling `enqueue` swaps the latest snapshot into a watch slot in O(1) without touching disk or
/// blocking the Tokio scheduler thread. A background task coalesces rapid bursts (15ms window) and
/// persists via `spawn_blocking` + atomic `.tmp` rename. Calling `flush().await` wakes the writer
/// immediately and guarantees the final checkpoint is durably on disk before returning.
pub struct AsyncCheckpointWriter {
    tx: Option<tokio::sync::watch::Sender<Option<(u64, TaskCheckpoint)>>>,
    flush_now: Arc<tokio::sync::Notify>,
    next_ver: AtomicU64,
    writes_completed: Arc<AtomicUsize>,
    handle: tokio::task::JoinHandle<()>,
}

impl AsyncCheckpointWriter {
    pub fn new(cfg_dir: &Path, task_id: &str) -> Self {
        Self::with_coalesce(cfg_dir, task_id, Duration::from_millis(15))
    }

    pub fn with_coalesce(cfg_dir: &Path, task_id: &str, coalesce: Duration) -> Self {
        let path = task_file(cfg_dir, task_id);
        let (tx, mut rx) = tokio::sync::watch::channel::<Option<(u64, TaskCheckpoint)>>(None);
        let flush_now = Arc::new(tokio::sync::Notify::new());
        let flush_now_bg = flush_now.clone();
        let writes_completed = Arc::new(AtomicUsize::new(0));
        let writes_bg = writes_completed.clone();

        let handle = tokio::spawn(async move {
            let mut last_flushed_ver: u64 = 0;
            loop {
                if rx.changed().await.is_err() {
                    break;
                }
                if !coalesce.is_zero() {
                    tokio::select! {
                        _ = tokio::time::sleep(coalesce) => {}
                        _ = flush_now_bg.notified() => {}
                    }
                }
                let snap = rx.borrow_and_update().clone();
                if let Some((ver, cp)) = snap {
                    if ver > last_flushed_ver {
                        let p = path.clone();
                        let res = tokio::task::spawn_blocking(move || write_task_file_compact(&p, &cp)).await;
                        if matches!(res, Ok(Ok(()))) {
                            last_flushed_ver = ver;
                            writes_bg.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
            // Final drain after sender closes so the last enqueued snapshot is guaranteed durable.
            let snap = rx.borrow_and_update().clone();
            if let Some((ver, cp)) = snap {
                if ver > last_flushed_ver {
                    let p = path.clone();
                    let res = tokio::task::spawn_blocking(move || write_task_file_compact(&p, &cp)).await;
                    if matches!(res, Ok(Ok(()))) {
                        writes_bg.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        });

        Self {
            tx: Some(tx),
            flush_now,
            next_ver: AtomicU64::new(0),
            writes_completed,
            handle,
        }
    }

    /// Enqueues the latest checkpoint snapshot without blocking on disk I/O.
    pub fn enqueue(&self, cp: TaskCheckpoint) {
        if let Some(ref tx) = self.tx {
            let ver = self.next_ver.fetch_add(1, Ordering::Relaxed) + 1;
            let _ = tx.send_replace(Some((ver, cp)));
        }
    }

    /// Number of coalesced atomic disk writes completed so far (useful for telemetry and tests).
    #[allow(dead_code)]
    pub fn writes_completed(&self) -> usize {
        self.writes_completed.load(Ordering::Relaxed)
    }

    /// Closes the channel, wakes any pending coalesce timer immediately, and awaits final flush.
    pub async fn flush(mut self) -> usize {
        self.tx.take();
        self.flush_now.notify_one();
        let _ = self.handle.await;
        self.writes_completed.load(Ordering::Relaxed)
    }
}

pub fn check_idempotency(cfg_dir: &Path, key: &str) -> Option<IdempotencyEntry> {
    load_idempotency_arc(cfg_dir).and_then(|map| map.get(key).cloned())
}

pub fn record_idempotency(
    cfg_dir: &Path,
    key: &str,
    task_id: Option<&str>,
    tool: &str,
    summary: &str,
) -> Result<(), String> {
    let path = idempotency_file(cfg_dir);
    let key_owned = key.to_string();
    let entry = IdempotencyEntry {
        key: key_owned.clone(),
        task_id: task_id.map(|s| s.to_string()),
        tool: tool.to_string(),
        completed_at: now_iso(),
        summary: crate::util::truncate_chars(summary, 180),
    };
    idempotency_cache().mutate_and_swap(
        &path,
        |s| serde_json::from_str(s).ok(),
        move |map| {
            map.insert(key_owned, entry);
            (true, ())
        },
        |p, map| {
            let s = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
            atomic_write(p, &s)
        },
    )
}

pub async fn record_idempotency_async(
    cfg_dir: PathBuf,
    key: String,
    task_id: Option<String>,
    tool: String,
    summary: String,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        record_idempotency(&cfg_dir, &key, task_id.as_deref(), &tool, &summary)
    })
    .await
    .map_err(|e| format!("idempotency join error: {e}"))?
}

pub fn clear_idempotency(cfg_dir: &Path, key: &str) -> Result<bool, String> {
    let path = idempotency_file(cfg_dir);
    idempotency_cache().mutate_and_swap(
        &path,
        |s| serde_json::from_str(s).ok(),
        |map| {
            let existed = map.remove(key).is_some();
            (existed, existed)
        },
        |p, map| {
            let s = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
            atomic_write(p, &s)
        },
    )
}

pub fn ledger_summary(cfg_dir: &Path, filter_key: Option<&str>) -> String {
    let dir = tasks_dir(cfg_dir);

    if let Some(k) = filter_key.filter(|s| !s.trim().is_empty()) {
        let k = k.trim();
        // Check exact task_id first (hot cache hit)
        if let Some(cp) = load_task_arc(cfg_dir, k) {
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
        // Check idempotency key (hot cache hit)
        if let Some(map) = load_idempotency_arc(cfg_dir) {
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
        return format!("No durable task or idempotency key found for '{k}'.");
    }

    let mut tasks: Vec<Arc<TaskCheckpoint>> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().to_string();
            if !name.ends_with(".json") || name.starts_with('_') {
                continue;
            }
            if let Some(cp) = task_cache().get_or_load(&ent.path(), |s| serde_json::from_str(s).ok()) {
                tasks.push(cp);
            }
        }
    }
    tasks.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    let idem_count = load_idempotency_arc(cfg_dir).map(|m| m.len()).unwrap_or(0);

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

#[cfg(test)]
mod durable_cache_tests {
    use super::*;

    #[test]
    fn test_ledger_and_idempotency_cache_hit_and_write_invalidation() {
        let td = std::env::temp_dir().join(format!("wmcp_durable_cache_{}", crate::util::rand_token(8)));
        std::fs::create_dir_all(&td).unwrap();

        // 1) Write-and-swap populates cache so subsequent reads do zero disk reads
        let cp = TaskCheckpoint {
            task_id: "job_42".into(),
            created_at: now_iso(),
            updated_at: now_iso(),
            total_steps: 2,
            completed_steps: 1,
            status: "running".into(),
            steps: BTreeMap::new(),
        };
        save_task(&td, &cp).unwrap();

        let tpath = task_file(&td, "job_42");
        let reads_before = task_cache().disk_read_count_for(&tpath);
        let a1 = load_task_arc(&td, "job_42").unwrap();
        let a2 = load_task_arc(&td, "job_42").unwrap();
        assert!(Arc::ptr_eq(&a1, &a2));
        assert_eq!(task_cache().disk_read_count_for(&tpath), reads_before);
        assert_eq!(a1.completed_steps, 1);

        // 2) Second write atomically swaps cache without disk read on next fetch
        let mut cp2 = (*a1).clone();
        cp2.completed_steps = 2;
        cp2.status = "completed".into();
        save_task(&td, &cp2).unwrap();
        let a3 = load_task_arc(&td, "job_42").unwrap();
        assert_eq!(a3.completed_steps, 2);
        assert_eq!(a3.status, "completed");
        assert_eq!(task_cache().disk_read_count_for(&tpath), reads_before);

        // 3) External disk edit invalidates cache via mtime/len check
        let mut cp_ext = (*a3).clone();
        cp_ext.status = "external_override_status".into();
        let raw = serde_json::to_string_pretty(&cp_ext).unwrap();
        std::fs::write(task_file(&td, "job_42"), raw).unwrap();
        let a4 = load_task_arc(&td, "job_42").unwrap();
        assert_eq!(a4.status, "external_override_status");
        assert_eq!(task_cache().disk_read_count_for(&tpath), reads_before + 1);

        // 4) Idempotency ledger cache hit + write invalidation + clear
        record_idempotency(&td, "submit_app_1", Some("job_42"), "Browser", "submitted").unwrap();
        let ipath = idempotency_file(&td);
        let idem_reads_before = idempotency_cache().disk_read_count_for(&ipath);
        let e1 = check_idempotency(&td, "submit_app_1").unwrap();
        let e2 = check_idempotency(&td, "submit_app_1").unwrap();
        assert_eq!(e1.summary, "submitted");
        assert_eq!(e2.summary, "submitted");
        assert_eq!(idempotency_cache().disk_read_count_for(&ipath), idem_reads_before);

        assert!(clear_idempotency(&td, "submit_app_1").unwrap());
        assert!(check_idempotency(&td, "submit_app_1").is_none());
        assert_eq!(idempotency_cache().disk_read_count_for(&ipath), idem_reads_before);

        let _ = std::fs::remove_dir_all(&td);
    }
}
