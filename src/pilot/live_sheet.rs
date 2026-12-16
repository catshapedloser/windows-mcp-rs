//! One document, one writer, one pending update. The model chooses marks,
//! native Excel renders changed cells, and a separate parser checks the
//! saved workbook. Never use an existing workbook or replay a failed edit.
use super::codex::PRIVATE;
use crate::{
    grid::Grid,
    mac::{
        document::{ensure_live, Document, Editor},
        excel::{self, LiveBook},
    },
    tools::R,
    workbook::{canvas::Canvas, Draft},
};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc::Sender, watch};
type Sink = Sender<(u64, Value)>;

#[derive(Clone)]
enum Frame {
    Waiting,
    Paint(Arc<Grid>),
    Finish(Arc<Grid>),
}
pub struct Receipt {
    pub name: String,
    pub pid: i32,
    pub cells: usize,
    pub frames: usize,
    pub groups: usize,
}
struct Job {
    id: u64,
    root: PathBuf,
    tx: Sink,
    revisions: watch::Receiver<u64>,
    generation: u64,
    alive: Arc<AtomicBool>,
}
impl Job {
    fn active(&self) -> bool {
        self.alive.load(Ordering::Acquire)
            && *self.revisions.borrow() == self.generation
            && !crate::interrupt::global().is_aborted()
            && !self.tx.is_closed()
    }
    fn open(&self, grid: &Grid) -> R<Option<LiveBook>> {
        let status = excel::grid_access(false);
        if ensure_live(|| self.active()).is_err() || status != 0 {
            if self.active() {
                let _ = self.tx.try_send((
                    PRIVATE,
                    json!({"phase":"sheet_preview","id":self.id,"excel":status}),
                ));
            }
            return Ok(None);
        }
        let blank = Canvas::new(grid.width, grid.height)?.grid();
        let name = format!("Pilot-Cells-{}.xlsx", crate::util::rand_token(12));
        let path = self.root.join(name);
        Draft::from_grid(blank.clone())?.save(&path, || self.active())?;
        let doc = Document::open(&path, Editor::Sheet, || self.active())?;
        LiveBook::new(doc, blank, || self.active()).map(Some)
    }
    fn run(&self, mut frames: watch::Receiver<Frame>) -> R<Option<Receipt>> {
        let mut book = None;
        let start = Instant::now();
        loop {
            // Wait off the provider and UI paths. One watch slot overwrites
            // intermediate raster states while Excel is applying a range.
            let changed = tokio::runtime::Handle::current().block_on(frames.changed());
            if changed.is_err() || !self.active() {
                return Err("Sheet editing stopped.".into());
            }
            let (grid, done) = match frames.borrow_and_update().clone() {
                Frame::Waiting => continue,
                Frame::Paint(g) => (g, false),
                Frame::Finish(g) => (g, true),
            };
            if book.is_none() {
                book = self.open(&grid)?;
                if book.is_none() {
                    return Ok(None);
                }
            }
            let sheet = book.as_mut().ok_or("Workbook closed.")?;
            if sheet.paint(&grid, || self.active())? {
                let _ = self.tx.try_send((
                    PRIVATE,
                    json!({"phase":"sheet_progress","id":self.id,
                    "pid":sheet.doc.pid,"window":sheet.doc.window,"groups":sheet.groups,
                    "frames":sheet.paints,"elapsed_ms":start.elapsed().as_millis()}),
                ));
            }
            if done {
                let cells = sheet.save(|| self.active())?;
                let name = sheet
                    .doc
                    .path
                    .file_name()
                    .and_then(|x| x.to_str())
                    .ok_or("Lost the workbook name.")?;
                return Ok(Some(Receipt {
                    name: name.to_owned(),
                    pid: sheet.doc.pid,
                    cells,
                    frames: sheet.paints,
                    groups: sheet.groups,
                }));
            }
        }
    }
}

pub struct Stream {
    latest: watch::Sender<Frame>,
    worker: tokio::task::JoinHandle<R<Option<Receipt>>>,
    alive: Arc<AtomicBool>,
}
impl Stream {
    pub fn start(
        id: u64,
        root: PathBuf,
        tx: Sink,
        revisions: watch::Receiver<u64>,
        generation: u64,
    ) -> Self {
        let (latest, rx) = watch::channel(Frame::Waiting);
        let alive = Arc::new(AtomicBool::new(true));
        let job = Job {
            id,
            root,
            tx,
            revisions,
            generation,
            alive: alive.clone(),
        };
        let worker = tokio::task::spawn_blocking(move || job.run(rx));
        Self {
            latest,
            worker,
            alive,
        }
    }
    pub fn paint(&self, grid: Grid) {
        if !self.latest.is_closed() {
            self.latest.send_replace(Frame::Paint(Arc::new(grid)));
        }
    }
    pub async fn finish(mut self, grid: Grid) -> R<Option<Receipt>> {
        self.latest.send_replace(Frame::Finish(Arc::new(grid)));
        tokio::time::timeout(Duration::from_secs(20), &mut self.worker)
            .await
            .map_err(|_| "Excel is still busy. I stopped without repeating any changes.")?
            .map_err(|_| "The workbook editor stopped responding.")?
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release)
    }
}
