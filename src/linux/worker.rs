//! Concurrent Linux accessibility/automation worker pool (API-compatible with macOS/Windows `Worker`).

use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Label {
    pub pt: (i32, i32),
    pub name: String,
}

pub struct Ctx {
    pub labels: Arc<Vec<Label>>,
    pub labels_dirty: bool,
}

impl Ctx {
    pub fn replace_labels(&mut self, labels: Vec<Label>) {
        self.labels = Arc::new(labels);
        self.labels_dirty = true;
        crate::agent::bump_labels_generation();
    }
}

pub struct Worker {
    labels: Arc<RwLock<(Instant, Arc<Vec<Label>>)>>,
}

const JOB_TIMEOUT: Duration = Duration::from_secs(90);

impl Worker {
    pub fn start() -> Worker {
        let stale_ts = Instant::now().checked_sub(Duration::from_secs(60)).unwrap_or_else(Instant::now);
        Worker {
            labels: Arc::new(RwLock::new((stale_ts, Arc::new(Vec::new())))),
        }
    }

    pub fn labels_snapshot(&self) -> Arc<Vec<Label>> {
        crate::client::labels(&self.labels).read().unwrap_or_else(|e| e.into_inner()).1.clone()
    }

    pub fn labels_snapshot_with_age(&self) -> (Arc<Vec<Label>>, Duration) {
        let handle=crate::client::labels(&self.labels);
        let g = handle.read().unwrap_or_else(|e| e.into_inner());
        (g.1.clone(), g.0.elapsed())
    }

    pub async fn run<R: Send + 'static>(&self, f: impl FnOnce(&mut Ctx) -> R + Send + 'static) -> R
    where
        R: From<WorkerTimeout>,
    {
        let shared = crate::client::labels(&self.labels);
        let current=crate::client::current();
        let batch_id = crate::action_journal::global_journal().active_batch_id();
        let handle = tokio::task::spawn_blocking(move || {
            let initial = shared.read().unwrap_or_else(|e| e.into_inner()).1.clone();
            let mut ctx = Ctx {
                labels: initial,
                labels_dirty: false,
            };
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::client::scope(current,||crate::action_journal::with_sync_batch_id(batch_id, || f(&mut ctx)))
            })) {
                Ok(val) => {
                    if ctx.labels_dirty {
                        if let Ok(mut w) = shared.write() {
                            *w = (Instant::now(), ctx.labels);
                        }
                    }
                    Some(val)
                }
                Err(_) => {
                    eprintln!("linux worker recovered from panic");
                    None
                }
            }
        });
        match tokio::time::timeout(JOB_TIMEOUT, handle).await {
            Ok(Ok(Some(r))) => r,
            _ => R::from(WorkerTimeout),
        }
    }
}

pub struct WorkerTimeout;

impl<T> From<WorkerTimeout> for Result<T, String> {
    fn from(_: WorkerTimeout) -> Self {
        Err("The Linux desktop automation call timed out.".into())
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
