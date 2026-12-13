//! Single automation thread for Accessibility work (keeps Snapshot labels consistent with the
//! actions that use them). A watchdog replaces the thread if a call hangs in an unresponsive app.

use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use super::ax::Label;

pub struct Ctx {
    /// Label -> point and element, from the last Snapshot.
    pub labels: Vec<Label>,
    pub labels_dirty: bool,
}

type Job = Box<dyn FnOnce(&mut Ctx) + Send>;

pub struct Worker {
    tx: Mutex<mpsc::Sender<Job>>,
    labels: Arc<Mutex<Vec<Label>>>,
}

const JOB_TIMEOUT: Duration = Duration::from_secs(90);

fn label_cache_path() -> std::path::PathBuf {
    std::env::temp_dir().join("mac-mcp-rs-last-labels.json")
}

fn load_cached_labels() -> Vec<Label> {
    let Ok(s) = std::fs::read_to_string(label_cache_path()) else { return Vec::new() };
    let Ok(rows) = serde_json::from_str::<Vec<(i32, i32, String)>>(&s) else { return Vec::new() };
    rows.into_iter().map(|(x, y, name)| Label { pt: (x, y), el: None, name }).collect()
}

fn save_cached_labels(labels: &[Label]) {
    if labels.is_empty() { return; }
    let rows: Vec<(i32, i32, &str)> = labels.iter().map(|l| (l.pt.0, l.pt.1, l.name.as_str())).collect();
    if let Ok(s) = serde_json::to_string(&rows) {
        let dst = label_cache_path();
        let tmp = dst.with_extension("json.tmp");
        if std::fs::write(&tmp, s).is_ok() {
            let _ = std::fs::rename(&tmp, &dst);
        }
    }
}

fn spawn(labels: Arc<Mutex<Vec<Label>>>) -> mpsc::Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    std::thread::Builder::new()
        .name("ax-worker".into())
        .spawn(move || {
            super::ax::set_global_timeout();
            while let Ok(job) = rx.recv() {
                let mut ctx = Ctx { labels: crate::util::lock_or_recover(&labels).clone(), labels_dirty: false };
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    job(&mut ctx);
                }));
                if res.is_err() {
                    eprintln!("mac ax-worker recovered from panic");
                } else {
                    if ctx.labels_dirty && !ctx.labels.is_empty() {
                        save_cached_labels(&ctx.labels);
                    }
                    *crate::util::lock_or_recover(&labels) = ctx.labels;
                }
            }
        })
        .expect("spawn worker");
    tx
}

impl Worker {
    pub fn start() -> Worker {
        let labels = Arc::new(Mutex::new(load_cached_labels()));
        Worker { tx: Mutex::new(spawn(labels.clone())), labels }
    }

    pub async fn run<R: Send + 'static>(&self, f: impl FnOnce(&mut Ctx) -> R + Send + 'static) -> R
    where
        R: From<WorkerTimeout>,
    {
        let (otx, orx) = tokio::sync::oneshot::channel();
        let job: Job = Box::new(move |c| {
            let _ = otx.send(f(c));
        });
        let _ = self.tx.lock().unwrap().send(job);
        match tokio::time::timeout(JOB_TIMEOUT, orx).await {
            Ok(Ok(r)) => r,
            _ => {
                eprintln!("ax-worker: job exceeded {JOB_TIMEOUT:?}; restarting worker");
                *self.tx.lock().unwrap() = spawn(self.labels.clone());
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
