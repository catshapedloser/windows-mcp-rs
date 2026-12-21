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
use sha2::{Digest, Sha256};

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

fn default_idem_status() -> String {
    "ok".into()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePreSig {
    pub existed: bool,
    pub len: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IdempotencyEntry {
    pub key: String,
    pub task_id: Option<String>,
    pub tool: String,
    pub completed_at: String,
    pub summary: String,
    #[serde(default = "default_idem_status")]
    pub status: String, // "in_flight" | "ok"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_file_sig: Option<FilePreSig>,
}

const PRE_SIG_FULL_HASH_LIMIT: u64 = 64 * 1024 * 1024;
const PRE_SIG_EDGE_BYTES: usize = 64 * 1024;

pub fn snapshot_file_sig(path: &Path) -> FilePreSig {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(meta) = std::fs::metadata(path) else {
        return FilePreSig {
            existed: false,
            len: 0,
            sha256: String::new(),
        };
    };
    let len = meta.len();
    let Ok(mut f) = std::fs::File::open(path) else {
        return FilePreSig {
            existed: true,
            len,
            sha256: String::new(),
        };
    };
    let mut hasher = Sha256::new();
    if len <= PRE_SIG_FULL_HASH_LIMIT {
        let mut buf = [0u8; 64 * 1024];
        loop {
            match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => hasher.update(&buf[..n]),
                Err(_) => {
                    return FilePreSig {
                        existed: true,
                        len,
                        sha256: String::new(),
                    };
                }
            }
        }
    } else {
        hasher.update(len.to_le_bytes());
        let mut edge = vec![0u8; PRE_SIG_EDGE_BYTES];
        if let Ok(n) = f.read(&mut edge) {
            hasher.update(&edge[..n]);
        }
        if f.seek(SeekFrom::End(-(PRE_SIG_EDGE_BYTES as i64))).is_ok() {
            if let Ok(n) = f.read(&mut edge) {
                hasher.update(&edge[..n]);
            }
        }
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    FilePreSig {
        existed: true,
        len,
        sha256: hex,
    }
}

fn file_materialized_after_intent(path: &Path, pre: Option<&FilePreSig>) -> bool {
    match pre {
        Some(p) if p.existed => {
            let cur = snapshot_file_sig(path);
            cur.existed && (cur.len != p.len || cur.sha256 != p.sha256)
        }
        _ => path.exists(),
    }
}

#[derive(Clone, Debug)]
pub enum IdempotencyDecision {
    /// Key has never started, or crashed in-flight BEFORE `expect_file` materialized on disk.
    Proceed,
    /// Key already completed normally (`status == "ok"`).
    SkipCompleted(IdempotencyEntry),
    /// Key was `in_flight` across an abrupt crash (`SIGKILL`) and `expect_file` already exists on disk;
    /// promoted atomically to `status == "ok"` so the side effect is NEVER duplicated.
    SkipReconciled(IdempotencyEntry),
    /// Key was `in_flight` across an abrupt crash with no `expect_file` to reconcile; fail closed
    /// (at-most-once) instead of blindly re-firing an opaque side effect.
    SkipInFlightUnreconciled(IdempotencyEntry),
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
        f.sync_all()
            .map_err(|e| format!("sync {}: {e}", tmp.display()))?;
    }
    #[cfg(not(unix))]
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|e| format!("open {}: {e}", tmp.display()))?;
        f.write_all(contents.as_bytes())
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        f.sync_all()
            .map_err(|e| format!("sync {}: {e}", tmp.display()))?;
    }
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

    /// Wakes the background writer immediately (bypassing the 15ms coalesce sleep) for
    /// high-durability checkpoints such as idempotent side-effect steps.
    pub fn flush_now(&self) {
        self.flush_now.notify_one();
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

pub fn begin_idempotency_intent(
    cfg_dir: &Path,
    key: &str,
    task_id: Option<&str>,
    tool: &str,
    expect_file: Option<&str>,
) -> Result<(), String> {
    let path = idempotency_file(cfg_dir);
    let key_owned = key.to_string();
    let ef_owned = expect_file
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let pre_file_sig = ef_owned.as_deref().map(|p| snapshot_file_sig(Path::new(p)));
    let entry = IdempotencyEntry {
        key: key_owned.clone(),
        task_id: task_id.map(|s| s.to_string()),
        tool: tool.to_string(),
        completed_at: now_iso(),
        summary: "in_flight_wal_intent".into(),
        status: "in_flight".into(),
        expect_file: ef_owned,
        pre_file_sig,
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

pub async fn begin_idempotency_intent_async(
    cfg_dir: PathBuf,
    key: String,
    task_id: Option<String>,
    tool: String,
    expect_file: Option<String>,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        begin_idempotency_intent(
            &cfg_dir,
            &key,
            task_id.as_deref(),
            &tool,
            expect_file.as_deref(),
        )
    })
    .await
    .map_err(|e| format!("idempotency intent join error: {e}"))?
}

pub fn record_idempotency_with_file(
    cfg_dir: &Path,
    key: &str,
    task_id: Option<&str>,
    tool: &str,
    summary: &str,
    expect_file: Option<&str>,
) -> Result<(), String> {
    let path = idempotency_file(cfg_dir);
    let key_owned = key.to_string();
    let ef_owned = expect_file
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let entry = IdempotencyEntry {
        key: key_owned.clone(),
        task_id: task_id.map(|s| s.to_string()),
        tool: tool.to_string(),
        completed_at: now_iso(),
        summary: crate::util::truncate_chars(summary, 180),
        status: "ok".into(),
        expect_file: ef_owned,
        pre_file_sig: None,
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

pub fn record_idempotency(
    cfg_dir: &Path,
    key: &str,
    task_id: Option<&str>,
    tool: &str,
    summary: &str,
) -> Result<(), String> {
    record_idempotency_with_file(cfg_dir, key, task_id, tool, summary, None)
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

/// Evaluates an existing idempotency record, reconciling any `in_flight` WAL intent
/// left behind by an abrupt crash (`SIGKILL`):
/// - `status != "in_flight"` -> `SkipCompleted`
/// - `status == "in_flight"` + `expect_file` exists on disk -> atomically promote to `"ok"` & `SkipReconciled`
/// - `status == "in_flight"` + `expect_file` absent on disk -> `Proceed` (crash happened before artifact committed)
/// - `status == "in_flight"` + no `expect_file` -> `SkipInFlightUnreconciled` (fail-closed at-most-once)
pub fn evaluate_and_reconcile_idempotency(
    cfg_dir: &Path,
    key: &str,
    step_expect_file: Option<&str>,
) -> IdempotencyDecision {
    let Some(prev) = check_idempotency(cfg_dir, key) else {
        return IdempotencyDecision::Proceed;
    };
    if prev.status != "in_flight" {
        return IdempotencyDecision::SkipCompleted(prev);
    }
    let resolved_ef = step_expect_file
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            prev.expect_file
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    if let Some(ef) = resolved_ef {
        if file_materialized_after_intent(Path::new(ef), prev.pre_file_sig.as_ref()) {
            let summary = format!("reconciled post-crash via expect_file ({ef})");
            let _ = record_idempotency_with_file(
                cfg_dir,
                key,
                prev.task_id.as_deref(),
                &prev.tool,
                &summary,
                Some(ef),
            );
            let promoted = check_idempotency(cfg_dir, key).unwrap_or(IdempotencyEntry {
                status: "ok".into(),
                summary,
                ..prev
            });
            return IdempotencyDecision::SkipReconciled(promoted);
        }
        return IdempotencyDecision::Proceed;
    }
    IdempotencyDecision::SkipInFlightUnreconciled(prev)
}

/// Clears an `in_flight` WAL intent ONLY on clean non-crash step failure (provided any
/// `expect_file` did NOT materialize on disk), so ordinary retries can proceed cleanly.
pub fn clear_idempotency_if_inflight(
    cfg_dir: &Path,
    key: &str,
    step_expect_file: Option<&str>,
) -> Result<bool, String> {
    let path = idempotency_file(cfg_dir);
    let step_ef_owned = step_expect_file
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    idempotency_cache().mutate_and_swap(
        &path,
        |s| serde_json::from_str(s).ok(),
        move |map| {
            let should_remove = match map.get(key) {
                Some(e) if e.status == "in_flight" => {
                    let ef = step_ef_owned.as_deref().or(e.expect_file.as_deref());
                    !ef.is_some_and(|p| {
                        file_materialized_after_intent(Path::new(p), e.pre_file_sig.as_ref())
                    })
                }
                _ => false,
            };
            if should_remove {
                map.remove(key);
                (true, true)
            } else {
                (false, false)
            }
        },
        |p, map| {
            let s = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
            atomic_write(p, &s)
        },
    )
}

pub async fn clear_idempotency_if_inflight_async(
    cfg_dir: PathBuf,
    key: String,
    step_expect_file: Option<String>,
) -> Result<bool, String> {
    tokio::task::spawn_blocking(move || {
        clear_idempotency_if_inflight(&cfg_dir, &key, step_expect_file.as_deref())
    })
    .await
    .map_err(|e| format!("idempotency clear join error: {e}"))?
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

    #[test]
    fn test_v089_two_phase_wal_idempotency_crash_reconciliation() {
        let td = std::env::temp_dir().join(format!(
            "wmcp_durable_wal_{}",
            crate::util::rand_token(8)
        ));
        std::fs::create_dir_all(&td).unwrap();

        // 1) Crash AFTER expect_file materialized -> reconcile & skip (0 duplicates, 0 lost steps)
        let f_done = td.join("step_040.txt");
        begin_idempotency_intent(
            &td,
            "k40",
            Some("g6"),
            "PowerShell",
            Some(&f_done.to_string_lossy()),
        )
        .unwrap();
        std::fs::write(&f_done, "step=040").unwrap();
        let d1 = evaluate_and_reconcile_idempotency(&td, "k40", Some(&f_done.to_string_lossy()));
        assert!(matches!(d1, IdempotencyDecision::SkipReconciled(_)));
        let after = check_idempotency(&td, "k40").unwrap();
        assert_eq!(after.status, "ok");

        // 2) Crash BEFORE expect_file materialized -> safe to Proceed once cleanly
        let f_missing = td.join("step_041.txt");
        begin_idempotency_intent(
            &td,
            "k41",
            Some("g6"),
            "PowerShell",
            Some(&f_missing.to_string_lossy()),
        )
        .unwrap();
        let d2 =
            evaluate_and_reconcile_idempotency(&td, "k41", Some(&f_missing.to_string_lossy()));
        assert!(matches!(d2, IdempotencyDecision::Proceed));

        // 3) Crash on opaque side effect without expect_file -> fail closed (at-most-once)
        begin_idempotency_intent(&td, "k_opaque", Some("g6"), "Browser", None).unwrap();
        let d3 = evaluate_and_reconcile_idempotency(&td, "k_opaque", None);
        assert!(matches!(d3, IdempotencyDecision::SkipInFlightUnreconciled(_)));

        // 4) Clean error clears in_flight when artifact absent so normal retries proceed
        assert!(clear_idempotency_if_inflight(&td, "k41", Some(&f_missing.to_string_lossy())).unwrap());
        assert!(check_idempotency(&td, "k41").is_none());

        // 5) Legacy _idempotency.json without status field deserializes as status="ok"
        let legacy = r#"{"k_legacy":{"key":"k_legacy","task_id":"t0","tool":"Wait","completed_at":"2026-01-01T00:00:00Z","summary":"old"}}"#;
        std::fs::write(idempotency_file(&td), legacy).unwrap();
        let d4 = evaluate_and_reconcile_idempotency(&td, "k_legacy", None);
        assert!(matches!(d4, IdempotencyDecision::SkipCompleted(_)));

        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn test_v090_overwrite_in_place_wal_pre_file_sig() {
        let td = std::env::temp_dir().join(format!(
            "wmcp_durable_overwrite_{}",
            crate::util::rand_token(8)
        ));
        std::fs::create_dir_all(&td).unwrap();

        // Pre-existing file before step executes.
        let target = td.join("config.txt");
        std::fs::write(&target, "old_content").unwrap();
        let target_s = target.to_string_lossy().to_string();

        // 1) Crash BEFORE overwrite mutates existing file -> MUST Proceed (never falsely skip!)
        begin_idempotency_intent(&td, "k_ow_pre", Some("g6_ow"), "FileSystem", Some(&target_s))
            .unwrap();
        let intent = check_idempotency(&td, "k_ow_pre").unwrap();
        assert_eq!(intent.status, "in_flight");
        let pre_sig = intent.pre_file_sig.as_ref().expect("pre_file_sig captured");
        assert!(pre_sig.existed);
        assert_eq!(pre_sig.len, 11);
        assert_eq!(pre_sig.sha256.len(), 64);

        let d_pre = evaluate_and_reconcile_idempotency(&td, "k_ow_pre", Some(&target_s));
        assert!(
            matches!(d_pre, IdempotencyDecision::Proceed),
            "crash before overwrite on existing file must Proceed, got {d_pre:?}"
        );

        // Clean error while unchanged clears in_flight so retry can proceed cleanly.
        assert!(clear_idempotency_if_inflight(&td, "k_ow_pre", Some(&target_s)).unwrap());
        assert!(check_idempotency(&td, "k_ow_pre").is_none());

        // 2) Crash AFTER equal-length overwrite mutates existing file -> MUST SkipReconciled!
        begin_idempotency_intent(
            &td,
            "k_ow_post",
            Some("g6_ow"),
            "FileSystem",
            Some(&target_s),
        )
        .unwrap();
        std::fs::write(&target, "NEW_CONTENT").unwrap(); // exact same length (11 bytes), different SHA-256!

        // Clean error after mutation already landed must NOT clear in_flight.
        assert!(!clear_idempotency_if_inflight(&td, "k_ow_post", Some(&target_s)).unwrap());

        let d_post = evaluate_and_reconcile_idempotency(&td, "k_ow_post", Some(&target_s));
        assert!(
            matches!(d_post, IdempotencyDecision::SkipReconciled(_)),
            "crash after equal-length overwrite must SkipReconciled, got {d_post:?}"
        );
        let after = check_idempotency(&td, "k_ow_post").unwrap();
        assert_eq!(after.status, "ok");

        let _ = std::fs::remove_dir_all(&td);
    }
}
