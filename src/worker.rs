//! Persistent single-threaded STA worker. COM, IUIAutomation, cache requests, and the
//! DXGI duplication are created once and reused for every call. The thread pumps window
//! messages while idle (required for a well-behaved STA), and a watchdog replaces the worker
//! if a call ever hangs inside an unresponsive target application.

use std::sync::mpsc;
use std::time::Duration;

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
    /// Optional live UIA element per label (populated when snapshotting a specific window_handle).
    pub label_els: Vec<Option<windows::Win32::UI::Accessibility::IUIAutomationElement>>,
}

type Job = Box<dyn FnOnce(&mut Ctx) + Send>;

struct Handle {
    tx: mpsc::Sender<Job>,
    event: isize,
}

pub struct Worker {
    h: std::sync::Mutex<Handle>,
    /// Labels survive a worker restart.
    labels: std::sync::Arc<std::sync::Mutex<Vec<(i32, i32)>>>,
}

const JOB_TIMEOUT: Duration = Duration::from_secs(35);

fn spawn(labels: std::sync::Arc<std::sync::Mutex<Vec<(i32, i32)>>>) -> Handle {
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
            let mut ctx = Ctx { uia, cap, ocr, labels: labels.lock().unwrap().clone(), label_els: Vec::new() };
            let _ = ready_tx.send(());
            let ev = HANDLE(ev as *mut _);
            loop {
                // Run everything queued.
                loop {
                    match rx.try_recv() {
                        Ok(job) => {
                            if let Err(_) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                job(&mut ctx);
                            })) {
                                eprintln!("sta-worker: caught panic in job; reinitializing UIA/capture");
                                if let Ok(u) = crate::uia::Uia::new() {
                                    ctx.uia = u;
                                }
                                ctx.cap = crate::capture::Capturer::new();
                                ctx.label_els.clear();
                            }
                            *labels.lock().unwrap() = ctx.labels.clone();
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
        let labels = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        Worker { h: std::sync::Mutex::new(spawn(labels.clone())), labels }
    }

    /// Run `f` on the STA thread and await the result.
    pub async fn run<R: Send + 'static>(&self, f: impl FnOnce(&mut Ctx) -> R + Send + 'static) -> R
    where
        R: From<WorkerTimeout>,
    {
        let (otx, orx) = tokio::sync::oneshot::channel();
        let job: Job = Box::new(move |c| {
            let _ = otx.send(f(c));
        });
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
