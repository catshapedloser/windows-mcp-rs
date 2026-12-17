//! Concurrent macOS Accessibility worker pool.
//!
//! Replaces the legacy single-threaded `mpsc` worker with `tokio::task::spawn_blocking` so parallel
//! UI `Batch` plans execute concurrently across Apple Silicon cores. Snapshot labels are stored in
//! `Arc<RwLock<Arc<Vec<Label>>>>` for O(1) pointer-swap sharing (zero per-call `Vec<Label>` clones),
//! and disk persistence (`mac-mcp-rs-last-labels.json`) runs on a detached background task.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once, RwLock};
use std::time::{Duration, Instant};

use super::ax::Label;

pub struct Ctx {
    /// O(1) shared snapshot of Label -> point and element, from the last Snapshot.
    pub labels: Arc<Vec<Label>>,
    pub labels_dirty: bool,
}

impl Ctx {
    /// Replaces the label snapshot in-place and marks it dirty for O(1) publication back to `Worker`.
    pub fn replace_labels(&mut self, labels: Vec<Label>) {
        self.labels = Arc::new(labels);
        self.labels_dirty = true;
        crate::agent::bump_labels_generation();
    }

    /// Replaces the label snapshot with an existing `Arc<Vec<Label>>` in O(1) (zero `Vec` clone).
    pub fn replace_labels_arc(&mut self, labels: Arc<Vec<Label>>) {
        self.labels = labels;
        self.labels_dirty = true;
        crate::agent::bump_labels_generation();
    }
}

pub struct Worker {
    labels: Arc<RwLock<(Instant, Arc<Vec<Label>>)>>,
}

const JOB_TIMEOUT: Duration = Duration::from_secs(90);

fn label_cache_path() -> std::path::PathBuf {
    crate::config::config_dir().join("pilot-labels.json")
}

fn load_cached_labels() -> Vec<Label> {
    if crate::privacy::global().is_zero_retention() {return Vec::new();}
    let Ok(s) = std::fs::read_to_string(label_cache_path()) else { return Vec::new() };
    let Ok(rows) = serde_json::from_str::<Vec<(i32, i32, String)>>(&s) else { return Vec::new() };
    rows.into_iter()
        .map(|(x, y, name)| {
            let mut label = Label { pt: (x, y), rect: None, el: None, name, kind: String::new(), scope: 0, standing: Default::default() };
            if label.pt == super::ax::NOWHERE {
                crate::ids::Element::leave(&mut label, 0);
            }
            label
        })
        .collect()
}

fn save_cached_labels(labels: &[Label]) {
    if labels.is_empty() || crate::privacy::global().is_zero_retention() {
        return;
    }
    static SAVE_LOCK: Mutex<()> = Mutex::new(());
    static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);
    let _guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let rows: Vec<(i32, i32, &str)> = labels.iter().map(|l| (l.pt.0, l.pt.1, l.name.as_str())).collect();
    if let Ok(s) = serde_json::to_string(&rows) {
        let dst = label_cache_path();
        let seq = SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = dst.with_file_name(format!("mac-mcp-rs-last-labels.{}.{}.tmp", std::process::id(), seq));
        if std::fs::write(&tmp, s).is_ok() {
            let _ = std::fs::rename(&tmp, &dst);
        }
    }
}

fn ensure_ax_timeout_initialized() {
    static INIT_AX: Once = Once::new();
    INIT_AX.call_once(|| {
        super::ax::set_global_timeout();
    });
}

impl Worker {
    pub fn forget_desktop(&self) {
        let mut out=self.labels.write().unwrap_or_else(|e|e.into_inner());
        *out=(Instant::now(),Arc::new(Vec::new()));
        super::ax::invalidate_snapshot_cache();
        super::sys::invalidate_windows_cache();
    }
    pub fn start() -> Worker {
        ensure_ax_timeout_initialized();
        let stale_ts = Instant::now().checked_sub(Duration::from_secs(60)).unwrap_or_else(Instant::now);
        let labels = Arc::new(RwLock::new((stale_ts, Arc::new(load_cached_labels()))));
        Worker { labels }
    }

    #[cfg(test)]
    pub(crate) fn start_with_labels(initial: Vec<Label>) -> Worker {
        Worker {
            labels: Arc::new(RwLock::new((Instant::now(), Arc::new(initial)))),
        }
    }

    #[cfg(test)]
    pub(crate) fn start_with_labels_at(initial: Vec<Label>, ts: Instant) -> Worker {
        Worker {
            labels: Arc::new(RwLock::new((ts, Arc::new(initial)))),
        }
    }

    /// O(1) pointer clone of the current label snapshot (zero `Vec` or `CFRetain` cloning).
    pub fn labels_snapshot(&self) -> Arc<Vec<Label>> {
        crate::client::labels(&self.labels).read().unwrap_or_else(|e| e.into_inner()).1.clone()
    }

    /// `[W24-01]` O(1) pointer clone with elapsed age since last publication (for 15s macro rebind TTL).
    pub fn labels_snapshot_with_age(&self) -> (Arc<Vec<Label>>, Duration) {
        let handle=crate::client::labels(&self.labels);
        let g = handle.read().unwrap_or_else(|e| e.into_inner());
        (g.1.clone(), g.0.elapsed())
    }

    /// `[W26-01]` Shared label-store handle for strictly read-only background pre-warming.
    pub fn labels_handle(&self) -> Arc<RwLock<(Instant, Arc<Vec<Label>>)>> {
        crate::client::labels(&self.labels)
    }

    pub async fn run<R: Send + 'static>(&self, f: impl FnOnce(&mut Ctx) -> R + Send + 'static) -> R
    where
        R: From<WorkerTimeout>,
    {
        let shared_labels = self.labels_handle();
        let client=crate::client::current();
        let epoch=crate::pilot::availability::epoch();
        let batch_id = crate::action_journal::global_journal().active_batch_id();
        let handle = tokio::task::spawn_blocking(move || {
            ensure_ax_timeout_initialized();
            let initial = shared_labels.read().unwrap_or_else(|e| e.into_inner()).1.clone();
            let mut ctx = Ctx {
                labels: initial,
                labels_dirty: false,
            };
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::client::scope(client.clone(),||crate::action_journal::with_sync_batch_id(batch_id, || f(&mut ctx)))
            }));
            match res {
                Ok(val) => {
                    if ctx.labels_dirty && epoch==crate::pilot::availability::epoch() {
                        let published = ctx.labels;
                        {
                            let mut w = shared_labels.write().unwrap_or_else(|e| e.into_inner());
                            *w = (Instant::now(), published.clone());
                        }
                        if client.is_none() && !published.is_empty() {
                            // Detached background persistence so disk I/O never blocks automation calls.
                            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                                rt.spawn_blocking(move || save_cached_labels(&published));
                            } else {
                                std::thread::spawn(move || save_cached_labels(&published));
                            }
                        }
                    }
                    Some(val)
                }
                Err(_) => {
                    eprintln!("mac ax-worker recovered from panic");
                    None
                }
            }
        });

        match tokio::time::timeout(JOB_TIMEOUT, handle).await {
            Ok(Ok(Some(r))) => r,
            Ok(Ok(None)) => R::from(WorkerTimeout),
            Ok(Err(_)) => {
                eprintln!("ax-worker: blocking task join failed");
                R::from(WorkerTimeout)
            }
            Err(_) => {
                eprintln!("ax-worker: job exceeded {JOB_TIMEOUT:?}");
                R::from(WorkerTimeout)
            }
        }
    }
}

pub struct WorkerTimeout;

impl<T> From<WorkerTimeout> for Result<T, String> {
    fn from(_: WorkerTimeout) -> Self {
        Err("The desktop automation call timed out (target application not responding); the worker was restarted.".into())
    }
}

impl From<WorkerTimeout> for bool {
    fn from(_: WorkerTimeout) -> Self {
        false
    }
}

impl From<WorkerTimeout> for Option<String> {
    fn from(_: WorkerTimeout) -> Self {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_concurrent_worker_runs_in_parallel() {
        let worker = Arc::new(Worker::start_with_labels(Vec::new()));
        let t0 = Instant::now();
        let mut handles = Vec::new();
        for i in 0..4usize {
            let w = worker.clone();
            handles.push(tokio::spawn(async move {
                w.run(move |_| -> Result<usize, String> {
                    std::thread::sleep(Duration::from_millis(150));
                    Ok(i)
                })
                .await
            }));
        }
        let mut sum = 0usize;
        for h in handles {
            sum += h.await.unwrap().unwrap();
        }
        let elapsed_ms = t0.elapsed().as_millis();
        assert_eq!(sum, 6);
        // One at a time, 4 x 150ms would take 600ms. Together it is about 150ms.
        assert!(
            elapsed_ms < 450,
            "expected concurrent worker execution (<450ms), got {elapsed_ms}ms"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_arc_labels_o1_pointer_swap_and_visibility() {
        let worker = Arc::new(Worker::start_with_labels(Vec::new()));
        let initial_ptr = worker.labels_snapshot();
        assert!(initial_ptr.is_empty());

        // Publish new labels via O(1) Arc pointer swap
        worker
            .run(|ctx| -> Result<(), String> {
                ctx.replace_labels(vec![
                    Label { pt: (10, 20), rect: None, el: None, name: "OK".into(), kind: String::new(), scope: 0, standing: Default::default() },
                    Label { pt: (30, 40), rect: None, el: None, name: "Cancel".into(), kind: String::new(), scope: 0, standing: Default::default() },
                ]);
                Ok(())
            })
            .await
            .unwrap();

        let snap1 = worker.labels_snapshot();
        assert_eq!(snap1.len(), 2);
        assert_eq!(snap1[0].name, "OK");
        assert!(!Arc::ptr_eq(&initial_ptr, &snap1));

        // Concurrent readers must share the exact same Arc allocation (zero deep-clone)
        let snap_from_run: Result<Arc<Vec<Label>>, String> = worker
            .run(|ctx| Ok(ctx.labels.clone()))
            .await;
        let snap2 = snap_from_run.unwrap();
        assert!(Arc::ptr_eq(&snap1, &snap2), "expected O(1) Arc pointer sharing across calls");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_worker_recovers_from_panic_without_poisoning() {
        let worker = Worker::start_with_labels(vec![Label { scope: 0, standing: Default::default(), kind: String::new(),
            pt: (5, 5),
            rect: None,
            el: None,
            name: "KeepMe".into(),
        }]);

        let panicked: Result<(), String> = worker
            .run(|ctx| {
                ctx.replace_labels(vec![]);
                panic!("simulated ax panic");
            })
            .await;
        assert!(panicked.is_err());

        // Labels from before the panic remain intact and subsequent calls still succeed.
        let count: Result<usize, String> = worker.run(|ctx| Ok(ctx.labels.len())).await;
        assert_eq!(count.unwrap(), 1);
    }

    #[test]
    fn test_w24_01_labels_snapshot_with_age_enforces_freshness_ttl() {
        let fresh = Worker::start_with_labels(vec![Label { scope: 0, standing: Default::default(), kind: String::new(),
            pt: (10, 20),
            rect: None,
            el: None,
            name: "Submit".into(),
        }]);
        let (lbls, age) = fresh.labels_snapshot_with_age();
        assert_eq!(lbls.len(), 1);
        assert!(age < Duration::from_secs(5));

        let stale_ts = Instant::now().checked_sub(Duration::from_secs(30)).unwrap();
        let stale = Worker::start_with_labels_at(
            vec![Label { pt: (10, 20), rect: None, el: None, name: "Submit".into(), kind: String::new(), scope: 0, standing: Default::default() }],
            stale_ts,
        );
        let (_lbls2, stale_age) = stale.labels_snapshot_with_age();
        assert!(stale_age > Duration::from_millis(crate::agent::LABEL_REBIND_MAX_AGE_MS));
    }
}
