//! Persistent single-threaded STA worker. COM, IUIAutomation, cache requests, and the
//! DXGI duplication are created once and reused for every call. The thread pumps window
//! messages while idle (required for a well-behaved STA), and a watchdog replaces the worker
//! if a call ever hangs inside an unresponsive target application.

use std::sync::{mpsc, Arc, RwLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MsgWaitForMultipleObjects, PeekMessageW, TranslateMessage, MSG, PM_REMOVE, QS_ALLINPUT,
};

pub struct Ctx {
    pub uia: crate::uia::Uia,
    pub cap: crate::capture::Capturer,
    pub ocr: crate::ocr::Ocr,
    /// Label -> screen point, from the last Snapshot.
    pub labels: Vec<(i32, i32)>,
    /// Label -> accessible element name, for zero-snapshot Click(text=...) matching.
    pub label_names: Vec<String>,
    /// Last targeted window_handle (for auto-refreshing labels after restart or page change).
    pub last_hwnd: Option<isize>,
    /// Optional live UIA element per label (populated when snapshotting a specific window_handle).
    pub label_els: Vec<Option<windows::Win32::UI::Accessibility::IUIAutomationElement>>,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct PersistedLabels {
    labels: Vec<(i32, i32)>,
    #[serde(default)]
    label_names: Vec<String>,
    #[serde(default)]
    last_hwnd: Option<isize>,
}

fn labels_cache_path() -> std::path::PathBuf {
    std::env::temp_dir().join("windows-mcp-rs-last-labels.json")
}

fn load_persisted_labels() -> PersistedLabels {
    std::fs::read_to_string(labels_cache_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_persisted_labels(labels: &[(i32, i32)], label_names: &[String], last_hwnd: Option<isize>) {
    crate::agent::bump_labels_generation();
    if crate::client::current().is_some() || crate::privacy::global().is_zero_retention(){return}
    let pl = PersistedLabels {
        labels: labels.to_vec(),
        label_names: label_names.to_vec(),
        last_hwnd,
    };
    if let Ok(s) = serde_json::to_string(&pl) {
        let p = labels_cache_path();
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, s).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

struct Job {
    owner:Option<std::sync::Arc<crate::client::Client>>,
    run:Box<dyn FnOnce(&mut Ctx) + Send>,
}
/// UIA pointers stay on the apartment that created them, even while the
/// currently selected MCP session changes between commands.
#[derive(Default)]
struct Selection{
    points:Vec<(i32,i32)>,names:Vec<String>,window:Option<isize>,
    elements:Vec<Option<windows::Win32::UI::Accessibility::IUIAutomationElement>>,
}
impl Selection {
    fn swap(&mut self,c:&mut Ctx){
        std::mem::swap(&mut self.points,&mut c.labels);
        std::mem::swap(&mut self.names,&mut c.label_names);
        std::mem::swap(&mut self.window,&mut c.last_hwnd);
        std::mem::swap(&mut self.elements,&mut c.label_els);
    }
}

struct Handle {
    tx: mpsc::Sender<Job>,
    event: isize,
}

#[derive(Clone, Debug)]
pub struct Label {
    pub pt: (i32, i32),
    pub name: String,
}

pub struct Worker {
    h: std::sync::Mutex<Handle>,
    /// `[W24-01]` Single atomic lock holding `(timestamp, Arc<Vec<Label>>)` so coordinates & names never tear.
    labels: Arc<RwLock<(Instant, Arc<Vec<Label>>)>>,
}

const JOB_TIMEOUT: Duration = Duration::from_secs(35);

fn spawn(
    labels: Arc<RwLock<(Instant, Arc<Vec<Label>>)>>,
) -> Handle {
    let (tx, rx) = mpsc::channel::<Job>();
    let event = unsafe { CreateEventW(None, false, false, None).expect("event") };
    let ev = event.0 as isize;
    let (ready_tx, ready_rx) = mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("sta-worker".into())
        .spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            }
            let uia = crate::uia::Uia::new().expect("IUIAutomation init");
            let cap = crate::capture::Capturer::new();
            let ocr = crate::ocr::Ocr::new();
            let persisted = load_persisted_labels();
            let (init_labels, init_names) = {
                let mem = labels.read().unwrap_or_else(|e| e.into_inner()).1.clone();
                if mem.is_empty() {
                    (persisted.labels, persisted.label_names)
                } else {
                    (
                        mem.iter().map(|l| l.pt).collect(),
                        mem.iter().map(|l| l.name.clone()).collect(),
                    )
                }
            };
            let mut ctx = Ctx {
                uia,
                cap,
                ocr,
                labels: init_labels,
                label_names: init_names,
                last_hwnd: persisted.last_hwnd,
                label_els: Vec::new(),
            };
            let mut selections=std::collections::HashMap::<String,(std::sync::Weak<crate::client::Client>,Selection)>::new();
            let _ = ready_tx.send(());
            let ev = HANDLE(ev as *mut _);
            loop {
                // Run everything queued.
                loop {
                    match rx.try_recv() {
                        Ok(job) => {
                            let Job{owner,run}=job;
                            selections.retain(|_,(who,_)|who.strong_count()>0);
                            let mut active=owner.as_ref().map(|who|&mut selections.entry(who.id.clone()).or_insert_with(||(std::sync::Arc::downgrade(who),Selection::default())).1);
                            if let Some(s)=&mut active{s.swap(&mut ctx)}
                            if let Err(_) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                crate::client::scope(owner.clone(),||run(&mut ctx));
                            })) {
                                eprintln!("sta-worker: caught panic in job; reinitializing UIA/capture");
                                if let Ok(u) = crate::uia::Uia::new() {
                                    ctx.uia = u;
                                }
                                ctx.cap = crate::capture::Capturer::new();
                                ctx.label_els.clear();
                            }
                            let combined: Vec<Label> = ctx
                                .labels
                                .iter()
                                .enumerate()
                                .map(|(i, &pt)| Label {
                                    pt,
                                    name: ctx.label_names.get(i).cloned().unwrap_or_default(),
                                })
                                .collect();
                            let published=owner.as_ref().map_or(&labels,|c|&c.labels);
                            *published.write().unwrap_or_else(|e| e.into_inner()) =
                                (Instant::now(), Arc::new(combined));
                            if let Some(s)=&mut active{s.swap(&mut ctx)}
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => return,
                    }
                }
                // Pump messages until a new job is signalled.
                unsafe {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    let r = MsgWaitForMultipleObjects(Some(&[ev]), false, 1000, QS_ALLINPUT);
                    let _ = r == WAIT_OBJECT_0;
                }
            }
        })
        .expect("spawn worker");
    let _ = ready_rx.recv();
    Handle { tx, event: ev }
}

impl Worker {
    pub fn start() -> Worker {
        let stale_ts = Instant::now().checked_sub(Duration::from_secs(60)).unwrap_or_else(Instant::now);
        let labels = Arc::new(RwLock::new((stale_ts, Arc::new(Vec::new()))));
        Worker {
            h: std::sync::Mutex::new(spawn(labels.clone())),
            labels,
        }
    }

    /// `[W22-02]` / `[W24-01]` Atomic snapshot of the most recent UIA/OCR labels for cross-OS macro rebinding.
    pub fn labels_snapshot(&self) -> Arc<Vec<Label>> {
        crate::client::labels(&self.labels).read().unwrap_or_else(|e| e.into_inner()).1.clone()
    }

    /// `[W24-01]` Atomic snapshot with age since last refresh for 15s macro rebinding TTL enforcement.
    pub fn labels_snapshot_with_age(&self) -> (Arc<Vec<Label>>, Duration) {
        let handle=crate::client::labels(&self.labels);
        let g = handle.read().unwrap_or_else(|e| e.into_inner());
        (g.1.clone(), g.0.elapsed())
    }

    /// Run `f` on the STA thread and await the result.
    pub async fn run<R: Send + 'static>(&self, f: impl FnOnce(&mut Ctx) -> R + Send + 'static) -> R
    where
        R: From<WorkerTimeout>,
    {
        let batch_id = crate::action_journal::global_journal().active_batch_id();
        let (otx, orx) = tokio::sync::oneshot::channel();
        let job=Job{owner:crate::client::current(),run:Box::new(move |c| {
            let res = crate::action_journal::with_sync_batch_id(batch_id, || f(c));
            let _ = otx.send(res);
        })};
        {
            let h = self.h.lock().unwrap();
            let _ = h.tx.send(job);
            unsafe {
                let _ = SetEvent(HANDLE(h.event as *mut _));
            }
        }
        match tokio::time::timeout(JOB_TIMEOUT, orx).await {
            Ok(Ok(r)) => r,
            _ => {
                // Abandon the hung thread; start a fresh worker for subsequent calls.
                eprintln!("sta-worker: job exceeded {JOB_TIMEOUT:?}; restarting worker");
                *self.h.lock().unwrap() = spawn(self.labels.clone());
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
