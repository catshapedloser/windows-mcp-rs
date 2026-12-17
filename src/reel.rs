//! What happened between the model's looks. While Pilot works in a window it
//! keeps the changes, in memory only, as a first picture plus what changed. A
//! model gets back what came and went: words for every model, frames for one
//! that sees. Nothing is spent when nothing came and went.

use std::collections::{hash_map::DefaultHasher, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// The side of one compared square, in pixels.
const TILE: usize = 32;
/// Changes closer together than this are one change.
const SPACING_MS: u64 = 80;
/// Pixels held beyond the three whole frames.
const BUDGET: usize = 32 << 20;
const REMEMBERED: usize = 32;
const MOST_LINES: usize = 6;
/// The most lines told as new, or as gone, by one watch.
const MOST_CHANGED: usize = 12;
const MOST_READS: usize = 6;
/// Fewer pixels than this passing by is a caret, not words.
const VANISHED: usize = 80;
/// A toast or a dialog, not a button blinking under a click. For builds with
/// no text reader, where size is the only sign it was worth telling.
#[cfg(any(test, not(target_os = "macos")))]
const NOTICEABLE: usize = 12_000;
const LINE_LIMIT: usize = 80;
const GAP: usize = 6;
/// Grey between the pieces of the picture to be read, so lines stay apart.
const APART: usize = 16;
/// The longest a caller's look waits to have the words read.
const READ_WITHIN: Duration = Duration::from_millis(1200);
const SHEET_WIDTH: usize = 1400;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Rect {
    fn with(self, o: Rect) -> Rect {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        let right = (self.x + self.w).max(o.x + o.w);
        let bottom = (self.y + self.h).max(o.y + o.h);
        Rect { x, y, w: right - x, h: bottom - y }
    }
}

fn crop(frame: &[u8], stride: usize, r: Rect) -> Vec<u8> {
    let mut out = Vec::with_capacity(r.w * r.h * 4);
    for row in r.y..r.y + r.h {
        let at = (row * stride + r.x) * 4;
        out.extend_from_slice(&frame[at..at + r.w * 4]);
    }
    out
}

fn blit(frame: &mut [u8], stride: usize, r: Rect, pixels: &[u8]) {
    for (row, line) in pixels.chunks_exact(r.w * 4).enumerate() {
        let at = ((r.y + row) * stride + r.x) * 4;
        frame[at..at + line.len()].copy_from_slice(line);
    }
}

/// The smallest box of changed squares, and how many changed.
fn changed(old: &[u8], new: &[u8], w: usize, h: usize) -> Option<(Rect, usize)> {
    let across = w.div_ceil(TILE);
    let mut found: Option<Rect> = None;
    let mut squares = 0;
    for top in (0..h).step_by(TILE) {
        let tall = TILE.min(h - top);
        let mut hit = vec![false; across];
        for row in top..top + tall {
            let at = row * w * 4;
            let (a, b) = (&old[at..at + w * 4], &new[at..at + w * 4]);
            if a == b {
                continue;
            }
            for (i, (x, y)) in a.chunks(TILE * 4).zip(b.chunks(TILE * 4)).enumerate() {
                hit[i] |= x != y;
            }
        }
        for (i, _) in hit.iter().enumerate().filter(|(_, hit)| **hit) {
            let r = Rect { x: i * TILE, y: top, w: TILE.min(w - i * TILE), h: tall };
            found = Some(found.map_or(r, |f| f.with(r)));
            squares += 1;
        }
    }
    found.map(|r| (r, squares))
}

/// macOS draws its own "being captured" badge where a window's three buttons
/// sit. It comes and goes by itself, and one change up there stretches the box
/// round a change lower down to the whole window. Painted over with the title
/// bar beside it, before frames are compared.
fn hide_badge(frame: &mut [u8], w: usize, h: usize) {
    const WIDE: usize = 80;
    const TALL: usize = 30;
    if w <= WIDE * 2 || h <= TALL * 2 {
        return;
    }
    for row in frame.chunks_exact_mut(w * 4).take(TALL) {
        let beside: [u8; 4] = [row[WIDE * 4], row[WIDE * 4 + 1], row[WIDE * 4 + 2], row[WIDE * 4 + 3]];
        for pixel in row[..WIDE * 4].chunks_exact_mut(4) {
            pixel.copy_from_slice(&beside);
        }
    }
}

/// Pixels that are neither how it was before nor how it is now.
fn passed(step: &[u8], before: &[u8], now: &[u8]) -> usize {
    step.chunks_exact(4)
        .zip(before.chunks_exact(4).zip(now.chunks_exact(4)))
        .filter(|(s, (b, n))| s != b && s != n)
        .count()
}

/// Pixels that are neither the first picture, the last, nor a blend of them.
/// A dialog fading in passes through blends. A toast that comes and goes does not.
#[cfg(any(test, not(target_os = "macos")))]
fn foreign(step: &[u8], before: &[u8], now: &[u8]) -> usize {
    step.chunks_exact(4)
        .zip(before.chunks_exact(4).zip(now.chunks_exact(4)))
        .filter(|(s, (b, n))| {
            (0..3).any(|i| s[i] < b[i].min(n[i]).saturating_sub(8) || s[i] > b[i].max(n[i]).saturating_add(8))
        })
        .count()
}

/// A blinking caret or a small spinner is not news.
fn tiny(rect: Rect, squares: usize) -> bool {
    rect.w <= TILE && squares < 3
}

struct Delta {
    seq: u64,
    at: u64,
    rect: Rect,
    pixels: Vec<u8>,
    /// Keeps the picture true at a mark, and is never told as a change.
    silent: bool,
}

/// One window's recent past.
#[derive(Default)]
pub struct Reel {
    w: usize,
    h: usize,
    /// The window before the oldest kept change.
    base: Vec<u8>,
    /// The window after the newest kept change.
    kept: Vec<u8>,
    /// The newest frame seen.
    live: Vec<u8>,
    deltas: VecDeque<Delta>,
    held: usize,
    next: u64,
    /// Changes already recorded, and the mark each was recorded after.
    seen: VecDeque<(u64, u64)>,
    /// The latest mark taken.
    marked: u64,
    /// Where repeats were left out since then.
    drift: Option<Rect>,
    /// Frames of this window taken in, changed or not.
    frames: u64,
    /// The window the newest frame is of.
    of: u32,
}

impl Reel {
    pub fn cursor(&self) -> u64 {
        self.next
    }

    /// A mark to ask from later: "what happened since here". What showed before
    /// it is news again when it shows after it.
    pub fn mark(&mut self) -> u64 {
        if let Some(rect) = self.drift.take() {
            let pixels = crop(&self.kept, self.w, rect);
            let at = self.deltas.back().map_or(0, |d| d.at);
            self.push(at, rect, pixels, true);
        }
        self.marked = self.next;
        self.next
    }

    fn push(&mut self, at: u64, rect: Rect, pixels: Vec<u8>, silent: bool) {
        self.held += pixels.len();
        self.deltas.push_back(Delta { seq: self.next, at, rect, pixels, silent });
        self.next += 1;
        while self.held > BUDGET && self.deltas.len() > 1 {
            let old = self.deltas.pop_front().expect("more than one");
            self.held -= old.pixels.len();
            blit(&mut self.base, self.w, old.rect, &old.pixels);
        }
    }

    /// Drop every picture, keeping the count so old marks stay meaningful.
    pub fn forget(&mut self) {
        let next = self.next;
        for buf in [&mut self.base, &mut self.kept, &mut self.live] {
            buf.fill(0);
        }
        for d in &mut self.deltas {
            d.pixels.fill(0);
        }
        *self = Reel { next, ..Reel::default() };
    }

    /// A frame of `w` by `h` BGRA pixels, `at` milliseconds into the watch.
    pub fn offer(&mut self, at: u64, w: usize, h: usize, frame: Vec<u8>) {
        if w == 0 || h == 0 || frame.len() != w * h * 4 {
            return;
        }
        if (w, h) != (self.w, self.h) || self.kept.is_empty() {
            self.forget();
            (self.w, self.h) = (w, h);
            (self.base, self.kept, self.live) = (frame.clone(), frame.clone(), frame);
            self.frames = 1;
            return;
        }
        self.frames += 1;
        self.live = frame;
        let Some((rect, squares)) = changed(&self.kept, &self.live, w, h) else {
            return;
        };
        if self.deltas.back().is_some_and(|d| at < d.at + SPACING_MS) {
            return;
        }
        let pixels = crop(&self.live, w, rect);
        let mut hasher = DefaultHasher::new();
        (rect, &pixels).hash(&mut hasher);
        let print = hasher.finish();
        // Noise is absorbed, so it cannot stretch the box of the next change.
        blit(&mut self.kept, w, rect, &pixels);
        if tiny(rect, squares) {
            return;
        }
        // A spinner going round is told once per mark, not once per turn.
        if self.seen.iter().any(|&(p, seq)| p == print && seq >= self.marked) {
            self.drift = Some(self.drift.map_or(rect, |d| d.with(rect)));
            return;
        }
        self.seen.push_back((print, self.next));
        if self.seen.len() > REMEMBERED {
            self.seen.pop_front();
        }
        self.push(at, rect, pixels, false);
    }

    /// Everything since the mark, cut to the part that changed and owned, so it
    /// can be read without holding up the stream.
    pub fn clip(&self, since: u64) -> Option<Clip> {
        let new: Vec<&Delta> = self.deltas.iter().filter(|d| d.seq >= since && !d.silent).collect();
        let union = new.iter().map(|d| d.rect).reduce(Rect::with)?;
        let mut state = self.base.clone();
        for d in self.deltas.iter().filter(|d| d.seq < since) {
            blit(&mut state, self.w, d.rect, &d.pixels);
        }
        let start = new[0].at;
        Some(Clip {
            w: union.w,
            h: union.h,
            first: crop(&state, self.w, union),
            last: crop(&self.live, self.w, union),
            steps: new
                .iter()
                .map(|d| Step {
                    at: d.at - start,
                    rect: Rect { x: d.rect.x - union.x, y: d.rect.y - union.y, ..d.rect },
                    pixels: d.pixels.clone(),
                })
                .collect(),
        })
    }
}

struct Step {
    at: u64,
    rect: Rect,
    pixels: Vec<u8>,
}

/// A short stretch of the past: the first picture, each change, and now.
pub struct Clip {
    w: usize,
    h: usize,
    first: Vec<u8>,
    steps: Vec<Step>,
    last: Vec<u8>,
}

/// Frames in reading order on one picture, for a model that sees.
pub struct Sheet {
    pub bgra: Vec<u8>,
    pub w: usize,
    pub h: usize,
    /// Milliseconds after the first change, one for each change shown.
    pub times: Vec<u64>,
    /// Whether a last frame was added to show how it looks now.
    pub now: bool,
}

impl Sheet {
    pub fn caption(&self) -> String {
        let mut order = vec!["before".to_string()];
        order.extend(self.times.iter().map(|t| seconds(*t)));
        if self.now {
            order.push("now".into());
        }
        format!("The part that changed, frames left to right then top to bottom: {}.", order.join(", "))
    }
}

fn seconds(ms: u64) -> String {
    format!("+{:.1} s", ms as f64 / 1000.0)
}

fn plain(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Whether a line was already among these, whole or as the larger part of one.
fn among(lines: &[String], line: &str) -> bool {
    lines
        .iter()
        .any(|l| l.contains(line) || (line.contains(l.as_str()) && l.len() * 5 >= line.len() * 4))
}

/// Whether `line` is one of these but for a misread letter or two, which is
/// how text caught in the middle of a scroll reads.
fn misread(lines: &[String], line: &str) -> bool {
    let letters = |t: &str| t.chars().filter(|c| c.is_alphanumeric()).collect::<Vec<char>>();
    let want = letters(line);
    // Short words differ by a letter and mean something else.
    if want.len() < 7 {
        return false;
    }
    let spare = (want.len() + 1) / 8;
    lines.iter().any(|l| {
        // The fewest changes that turn `want` into some stretch of this line.
        let mut row: Vec<usize> = (0..=want.len()).collect();
        letters(l).iter().any(|c| {
            let mut diagonal = row[0];
            for i in 1..=want.len() {
                let next = (diagonal + usize::from(want[i - 1] != *c)).min(row[i] + 1).min(row[i - 1] + 1);
                diagonal = row[i];
                row[i] = next;
            }
            row[want.len()] <= spare
        })
    })
}

impl Clip {
    /// The part around a change, a square more on each side so words at the
    /// edge are whole.
    fn around(&self, r: Rect) -> Rect {
        let (x, y) = (r.x.saturating_sub(TILE), r.y.saturating_sub(TILE));
        Rect { x, y, w: (r.x + r.w + TILE).min(self.w) - x, h: (r.y + r.h + TILE).min(self.h) - y }
    }

    /// Text that showed after the first picture and is gone now, with when it
    /// showed. `read` gets one picture and returns its lines with the height of
    /// each, or `None` when it could not read in time, which is passed on.
    pub fn came_and_went(
        &self,
        read: impl FnOnce(&[u8], usize, usize) -> Option<Vec<(usize, String)>>,
    ) -> Option<Vec<(u64, String)>> {
        // Only a change with pixels that are neither as before nor as now took
        // something away. Typing and ordinary updates cost no reading.
        let mut moved: Vec<usize> = (0..self.steps.len())
            .filter(|&i| {
                let s = &self.steps[i];
                passed(&s.pixels, &crop(&self.first, self.w, s.rect), &crop(&self.last, self.w, s.rect)) >= VANISHED
            })
            .collect();
        if moved.is_empty() {
            return Some(Vec::new());
        }
        // Messages are small. A scroll or a page change is large and not news.
        moved.sort_by_key(|&i| self.steps[i].rect.w * self.steps[i].rect.h);
        moved.truncate(MOST_READS);
        // Everything worth reading goes into one picture: reading once is far
        // quicker than reading each piece.
        let mut pieces: Vec<(Option<u64>, Rect, Vec<u8>)> = Vec::new();
        let mut areas: Vec<Rect> = Vec::new();
        let mut state = self.first.clone();
        for (i, step) in self.steps.iter().enumerate() {
            blit(&mut state, self.w, step.rect, &step.pixels);
            if !moved.contains(&i) {
                continue;
            }
            let around = self.around(step.rect);
            if !areas.contains(&around) {
                areas.push(around);
                pieces.push((None, around, crop(&self.first, self.w, around)));
                pieces.push((None, around, crop(&self.last, self.w, around)));
            }
            pieces.push((Some(step.at), around, crop(&state, self.w, around)));
        }
        let wide = pieces.iter().map(|p| p.1.w).max().unwrap_or(0);
        let tall: usize = pieces.iter().map(|p| p.1.h + APART).sum();
        let mut sheet = vec![128u8; wide * tall * 4];
        let mut bands = Vec::new();
        let mut top = 0;
        for (at, around, pixels) in &pieces {
            blit(&mut sheet, wide, Rect { x: 0, y: top, w: around.w, h: around.h }, pixels);
            bands.push((*at, top..top + around.h));
            top += around.h + APART;
        }
        let mut found = read(&sheet, wide, tall)?;
        found.sort_by_key(|line| line.0);
        let within = |y: usize| bands.iter().find(|b| b.1.contains(&y)).map(|b| b.0);
        let found: Vec<(Option<u64>, String, String)> = found
            .into_iter()
            .filter_map(|(y, l)| Some((within(y)?, plain(&l), l.trim().chars().take(LINE_LIMIT).collect())))
            .filter(|(_, key, _): &(_, String, _)| key.chars().filter(|c| c.is_alphabetic()).count() >= 3)
            .collect();
        let known: Vec<String> = found.iter().filter(|f| f.0.is_none()).map(|f| f.1.clone()).collect();
        let mut told: Vec<String> = Vec::new();
        let mut gone = Vec::new();
        for (at, key, shown) in found {
            let Some(at) = at else { continue };
            // A clock or a percentage ticking is one line, not many.
            let shape: String = key.chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect();
            if gone.len() == MOST_LINES || among(&known, &key) || misread(&known, &key) || told.contains(&shape) {
                continue;
            }
            told.push(shape);
            gone.push((at, shown));
        }
        Some(gone)
    }


    /// Whether something big showed that is in neither the first picture nor the last.
    #[cfg(any(test, not(target_os = "macos")))]
    pub fn flashed(&self) -> bool {
        self.steps.iter().any(|s| {
            foreign(&s.pixels, &crop(&self.first, self.w, s.rect), &crop(&self.last, self.w, s.rect)) >= NOTICEABLE
        })
    }

    /// Up to `most` frames: the one before, then changes spread over the clip,
    /// always ending on the newest.
    pub fn sheet(&self, most: usize) -> Sheet {
        let n = self.steps.len();
        let room = most.max(2) - 1;
        let picked: Vec<usize> = if n <= room {
            (0..n).collect()
        } else {
            (1..=room).map(|i| i * n / room - 1).collect()
        };
        let mut state = self.first.clone();
        let mut cells = vec![state.clone()];
        let mut times = Vec::new();
        for (i, step) in self.steps.iter().enumerate() {
            blit(&mut state, self.w, step.rect, &step.pixels);
            if picked.contains(&i) {
                cells.push(state.clone());
                times.push(step.at);
            }
        }
        let now = state != self.last;
        if now {
            cells.push(self.last.clone());
        }
        let across = if self.w >= self.h * 2 {
            1
        } else if cells.len() <= 4 {
            2
        } else {
            3
        }
        .min(cells.len());
        let down = cells.len().div_ceil(across);
        let w = across * self.w + (across - 1) * GAP;
        let h = down * self.h + (down - 1) * GAP;
        // Grey between frames, so their edges read.
        let mut bgra = vec![128u8; w * h * 4];
        for (i, cell) in cells.iter().enumerate() {
            let at = Rect { x: (i % across) * (self.w + GAP), y: (i / across) * (self.h + GAP), w: self.w, h: self.h };
            blit(&mut bgra, w, at, cell);
        }
        let shrink = w.div_ceil(SHEET_WIDTH);
        if shrink <= 1 {
            return Sheet { bgra, w, h, times, now };
        }
        let (sw, sh) = (w / shrink, h / shrink);
        let mut small = Vec::with_capacity(sw * sh * 4);
        for y in 0..sh {
            for x in 0..sw {
                for c in 0..4 {
                    let mut sum = 0usize;
                    for dy in 0..shrink {
                        for dx in 0..shrink {
                            sum += bgra[((y * shrink + dy) * w + x * shrink + dx) * 4 + c] as usize;
                        }
                    }
                    small.push((sum / (shrink * shrink)) as u8);
                }
            }
        }
        Sheet { bgra: small, w: sw, h: sh, times, now }
    }
}

/// How long a window stays watched after it was last worked in.
const IDLE: Duration = Duration::from_secs(30);

struct Watched {
    window: u32,
    until: Instant,
    running: bool,
    /// Why the window could not be watched, if it could not.
    failed: Option<&'static str>,
}

fn watched() -> MutexGuard<'static, Watched> {
    static W: OnceLock<Mutex<Watched>> = OnceLock::new();
    W.get_or_init(|| Mutex::new(Watched { window: 0, until: Instant::now(), running: false, failed: None }))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn reel() -> MutexGuard<'static, Reel> {
    static R: OnceLock<Mutex<Reel>> = OnceLock::new();
    R.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// The whole screen, for builds that do not watch one window.
pub const ALL: u32 = u32::MAX;

/// Keep watching this window. It costs next to nothing while nothing moves.
pub fn watch(window: u32) {
    // A measurement switch for the harness, to compare before and after on one build.
    if window == 0 || cfg!(test) || std::env::var("PILOT_STREAM").as_deref() == Ok("0") {
        return;
    }
    let mut w = watched();
    w.window = window;
    w.until = Instant::now() + IDLE;
    if !w.running {
        w.running = std::thread::Builder::new().name("reel".into()).spawn(eye::run).is_ok();
    }
}

/// For an agent that asks and is told nothing: whether anything was watching.
pub fn account() -> String {
    let (window, running, failed) = {
        let w = watched();
        (w.window, w.running, w.failed)
    };
    match failed {
        Some(why) => format!("Nothing was watched: {why}."),
        None if !running => "Nothing was being watched. Look at the window or act in it first.".into(),
        None => format!(
            "Nothing came and went since you last looked ({} watched, {} frames taken in).",
            if window == ALL { "the screen".into() } else { format!("window_handle {window}") },
            reel().frames
        ),
    }
}

/// A mark for "from here on".
pub fn mark() -> u64 {
    reel().mark()
}

fn since(mark: u64) -> (Option<Clip>, u64) {
    let mut reel = reel();
    (reel.clip(mark), reel.mark())
}

#[cfg(target_os = "macos")]
fn lines(bgra: &[u8], w: usize, h: usize) -> Option<Vec<(usize, String)>> {
    crate::mac::look::recognize_text_bgra_bounded(bgra, w as u32, h as u32, true, READ_WITHIN)
        .ok()
        .map(|found| found.into_iter().map(|l| (l.cy.max(0) as usize, l.text)).collect())
}

#[cfg(not(target_os = "macos"))]
fn lines(_: &[u8], _: usize, _: usize) -> Option<Vec<(usize, String)>> {
    Some(Vec::new())
}

/// The lines that came and went after the mark, and the mark to ask from next.
/// `None` means something passed by and could not be read in time.
/// Reading takes a moment, so call it off the async threads.
pub fn gone(mark: u64) -> (Option<Vec<(u64, String)>>, u64) {
    let (clip, next) = since(mark);
    (clip.map_or_else(|| Some(Vec::new()), |c| c.came_and_went(lines)), next)
}

/// What the model is told about them.
pub fn said(gone: Option<&[(u64, String)]>) -> Option<String> {
    let Some(gone) = gone else {
        return Some("Something showed and went since your last look. Screenshot action=replay shows it.".into());
    };
    let told = gone
        .iter()
        .map(|(at, line)| format!("\"{line}\" ({})", seconds(*at)))
        .collect::<Vec<_>>()
        .join(", ");
    (!told.is_empty()).then(|| format!("Shown and already gone since your last look: {told}."))
}

/// Whether a frame of this window has arrived.
pub fn holds(window: u32) -> bool {
    reel().of == window
}

/// The lines on the watched window's newest frame, or `None` when they could not
/// be read in time. Reading takes a moment, so call it off the async threads.
pub fn words_now() -> Option<Vec<String>> {
    let (live, w, h) = {
        let reel = reel();
        (reel.live.clone(), reel.w, reel.h)
    };
    if live.is_empty() {
        return None;
    }
    Some(lines(&live, w, h)?.into_iter().map(|(_, text)| text).collect())
}

/// The lines of `to` that are not in `from`, each once.
pub fn new_lines(from: &[String], to: &[String]) -> Vec<String> {
    let had: std::collections::HashSet<String> = from.iter().map(|l| plain(l)).collect();
    let mut told = std::collections::HashSet::new();
    to.iter()
        .filter(|l| {
            let key = plain(l);
            !key.is_empty() && !had.contains(&key) && told.insert(key)
        })
        .take(MOST_CHANGED)
        .map(|l| l.trim().chars().take(LINE_LIMIT).collect())
        .collect()
}

/// The frames since the mark as one JPEG, with what the frames are.
pub fn picture(mark: u64) -> Option<(Vec<u8>, String)> {
    let sheet = since(mark).0?.sheet(9);
    let (w, h) = (u16::try_from(sheet.w).ok()?, u16::try_from(sheet.h).ok()?);
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, 70)
        .encode(&sheet.bgra, w, h, jpeg_encoder::ColorType::Bgra)
        .ok()?;
    Some((out, sheet.caption()))
}

#[cfg(target_os = "macos")]
mod eye {
    use super::{hide_badge, reel, watched, Instant};

    extern "C" {
        fn wmcp_window_stream_start(window_id: u32, fps: u32) -> i32;
        fn wmcp_window_stream_next(out: *mut u8, cap: usize, w: *mut u32, h: *mut u32, seq: *mut u64, wait_ms: u32) -> i32;
        fn wmcp_window_stream_stop();
    }

    /// Frames a second at most. The system sends one only when the window changes.
    const FPS: u32 = 20;

    /// A password manager or a private window is never watched.
    fn private(window: u32) -> bool {
        crate::mac::sys::windows()
            .iter()
            .find(|w| w.id == window)
            .is_none_or(|w| {
                let guard = crate::privacy::global();
                guard.is_sensitive_app(&w.app) || guard.is_sensitive_app(&w.title)
            })
    }

    pub(super) fn run() {
        let started = Instant::now();
        let mut on = 0u32;
        let mut seq = 0u64;
        let mut buf = vec![0u8; 4 << 20];
        let mut asked = Instant::now() - std::time::Duration::from_secs(1);
        let mut locked = false;
        let mut readied = None::<Instant>;
        loop {
            // While watching, keep the reader up so what flashes by is told at once.
            if readied.is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(40)) {
                readied = Some(Instant::now());
                crate::mac::look::keep_reader_ready();
            }
            // Asking macOS about the session is not free, so not for every frame.
            if asked.elapsed() >= std::time::Duration::from_secs(1) {
                asked = Instant::now();
                locked = crate::pilot::availability::require_desktop().is_err();
            }
            let window = {
                let mut w = watched();
                if Instant::now() >= w.until
                    || crate::interrupt::global().is_aborted()
                    || locked
                {
                    // Cleaned up while holding the lock, so a new watch cannot start under it.
                    unsafe { wmcp_window_stream_stop() };
                    reel().forget();
                    w.running = false;
                    return;
                }
                w.window
            };
            if window != on {
                unsafe { wmcp_window_stream_stop() };
                reel().forget();
                let failed = if private(window) {
                    Some("that window is private")
                } else {
                    match unsafe { wmcp_window_stream_start(window, FPS) } {
                        0 => None,
                        -10 => Some("screen recording is not available to Pilot right now"),
                        -13 => Some("macOS does not offer that window for capture"),
                        _ => Some("macOS did not start the capture"),
                    }
                };
                watched().failed = failed;
                if failed.is_some() {
                    on = 0;
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    continue;
                }
                on = window;
                seq = 0;
            }
            let (mut w, mut h) = (0u32, 0u32);
            let code = unsafe { wmcp_window_stream_next(buf.as_mut_ptr(), buf.len(), &mut w, &mut h, &mut seq, 200) };
            let size = w as usize * h as usize * 4;
            match code {
                0 => {
                    let mut frame = buf[..size].to_vec();
                    hide_badge(&mut frame, w as usize, h as usize);
                    let mut reel = reel();
                    reel.offer(started.elapsed().as_millis() as u64, w as usize, h as usize, frame);
                    reel.of = on;
                }
                -2 => buf.resize(size, 0),
                -1 => on = 0,
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 320;
    const H: usize = 160;
    const WHITE: u8 = 255;

    fn blank() -> Vec<u8> {
        vec![WHITE; W * H * 4]
    }

    #[test]
    fn a_fade_from_one_state_to_the_next_is_not_something_that_vanished() {
        let mut reel = Reel::default();
        let mark = reel.mark();
        let boxed = |shade| with(blank(), 40, 40, 200, 100, shade);
        for (at, frame) in [(0, blank()), (500, boxed(130)), (1000, boxed(10))] {
            reel.offer(at, W, H, frame);
        }
        assert!(!reel.clip(mark).expect("two changes").flashed());
    }

    #[test]
    fn a_toast_that_came_and_went_is_noticed_and_a_blinking_button_is_not() {
        for (wide, tall, noticed) in [(100, 40, false), (200, 100, true)] {
            let mut reel = Reel::default();
            let mark = reel.mark();
            for (at, frame) in [(0, blank()), (500, with(blank(), 40, 40, wide, tall, 10)), (1000, blank())] {
                reel.offer(at, W, H, frame);
            }
            assert_eq!(reel.clip(mark).expect("two changes").flashed(), noticed, "{wide} by {tall}");
        }
    }

    #[test]
    fn a_flash_seen_before_is_news_again_after_a_new_mark() {
        let flash = || with(blank(), 40, 40, 100, 40, 10);
        let mut reel = Reel::default();
        for (at, frame) in [(0, blank()), (500, flash()), (1000, blank())] {
            reel.offer(at, W, H, frame);
        }
        let mark = reel.mark();
        assert!(reel.clip(mark).is_none());
        reel.offer(1500, W, H, flash());
        reel.offer(2000, W, H, blank());
        assert_eq!(reel.clip(mark).expect("told again").steps.len(), 2);
    }

    #[test]
    fn a_repeat_left_out_does_not_leave_the_next_mark_with_a_stale_picture() {
        let flash = || with(blank(), 40, 40, 100, 40, 10);
        let mut reel = Reel::default();
        for (at, frame) in [(0, blank()), (500, flash()), (1000, blank()), (1500, flash())] {
            reel.offer(at, W, H, frame);
        }
        let mark = reel.mark();
        reel.offer(2000, W, H, blank());
        let clip = reel.clip(mark).expect("it went");
        assert!(clip.first.chunks_exact(4).any(|p| p[0] == 10), "the flash was on screen at the mark");
    }

    /// A box of one shade, standing for a message with that "text".
    fn with(mut frame: Vec<u8>, x: usize, y: usize, w: usize, h: usize, shade: u8) -> Vec<u8> {
        blit(&mut frame, W, Rect { x, y, w, h }, &vec![shade; w * h * 4]);
        frame
    }

    /// Reads each band of a shade as the words it stands for, with its height.
    fn read(pixels: &[u8], w: usize, h: usize) -> Option<Vec<(usize, String)>> {
        let mut out = Vec::new();
        for (shade, word) in [(10u8, "Saving"), (20, "Could not save"), (30, "Saved")] {
            let has = |y: usize| pixels[y * w * 4..(y + 1) * w * 4].contains(&shade);
            let mut y = 0;
            while y < h {
                let top = y;
                while y < h && has(y) {
                    y += 1;
                }
                if y > top {
                    out.push(((top + y) / 2, word.to_string()));
                } else {
                    y += 1;
                }
            }
        }
        Some(out)
    }

    fn reel(frames: &[Vec<u8>]) -> Reel {
        let mut reel = Reel::default();
        for (i, frame) in frames.iter().enumerate() {
            reel.offer(i as u64 * 100, W, H, frame.clone());
        }
        reel
    }

    #[test]
    fn the_capture_badge_does_not_stretch_a_change_to_the_whole_window() {
        let shown = |mut frame: Vec<u8>| {
            hide_badge(&mut frame, W, H);
            frame
        };
        let before = shown(blank());
        let after = shown(with(with(blank(), 4, 4, 54, 16, 10), 150, 100, 40, 16, 20));
        let (rect, _) = changed(&before, &after, W, H).expect("the message");
        assert!(rect.y >= 96, "{}", rect.y);
    }

    #[test]
    fn a_watch_tells_only_the_lines_that_turned_over() {
        let lines = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let before = lines(&["Calculator", "4,817×26", "AC"]);
        let after = lines(&["calculator ", "125,242", "AC", "125,242"]);
        assert_eq!(new_lines(&before, &after), lines(&["125,242"]));
        assert_eq!(new_lines(&after, &before), lines(&["4,817×26"]));
        assert!(new_lines(&before, &before).is_empty());
    }

    #[test]
    fn a_misread_of_a_line_still_there_is_not_news_but_a_new_message_is() {
        let known: Vec<String> = ["confirmed: full-path", "test it, run the demo running", "save changes", "message"].map(String::from).into();
        for junk in ["confirmedi", "the demo runnino"] {
            assert!(misread(&known, junk), "{junk}");
        }
        for news in ["changes saved", "message sent", "upload failed", "saved"] {
            assert!(!misread(&known, news), "{news}");
        }
    }

    #[test]
    fn a_message_that_flashed_by_is_reported_and_one_that_stayed_is_not() {
        let toast = |shade| with(blank(), 100, 64, 128, 32, shade);
        let reel = reel(&[blank(), toast(10), toast(20), toast(30)]);
        let gone = reel.clip(0).unwrap().came_and_went(read).unwrap();
        assert_eq!(gone, vec![(0, "Saving".into()), (100, "Could not save".into())]);
    }

    #[test]
    fn what_cannot_be_read_in_time_is_said_to_have_passed() {
        let toast = |shade| with(blank(), 100, 64, 128, 32, shade);
        let clip = reel(&[blank(), toast(10), blank()]).clip(0).unwrap();
        let unread = clip.came_and_went(|_, _, _| None);
        assert!(unread.is_none());
        assert!(said(unread.as_deref()).unwrap().contains("action=replay"));
        assert!(said(Some(&[])).is_none());
    }

    #[test]
    fn text_still_arriving_costs_no_reading() {
        let typed = |w| with(blank(), 32, 64, w, 32, 10);
        let reel = reel(&[blank(), typed(64), typed(128), typed(192)]);
        let gone = reel.clip(0).unwrap().came_and_went(|_, _, _| panic!("nothing vanished"));
        assert!(gone.unwrap().is_empty());
    }

    #[test]
    fn one_change_that_is_still_there_costs_no_reading() {
        let reel = reel(&[blank(), with(blank(), 0, 0, 128, 64, 30)]);
        let gone = reel.clip(0).unwrap().came_and_went(|_, _, _| panic!("nothing to read"));
        assert!(gone.unwrap().is_empty());
    }

    #[test]
    fn a_blinking_caret_and_a_still_screen_record_nothing() {
        let caret = with(blank(), 40, 40, 2, 20, 0);
        let reel = reel(&[blank(), caret.clone(), blank(), caret, blank(), blank()]);
        assert!(reel.clip(0).is_none());
    }

    #[test]
    fn an_animation_going_round_in_place_is_kept_once() {
        let spin = |shade| with(blank(), 64, 64, 64, 64, shade);
        let frames: Vec<_> = std::iter::once(blank())
            .chain((0..12).map(|i| spin([40u8, 50, 60][i % 3])))
            .collect();
        assert_eq!(reel(&frames).deltas.len(), 3);
    }

    #[test]
    fn a_mark_asks_only_for_what_came_after_it() {
        let toast = |shade| with(blank(), 100, 64, 128, 32, shade);
        let mut reel = reel(&[blank(), toast(10), blank()]);
        let mark = reel.cursor();
        assert!(reel.clip(mark).is_none());
        reel.offer(1000, W, H, toast(20));
        reel.offer(1100, W, H, blank());
        let gone = reel.clip(mark).unwrap().came_and_went(read).unwrap();
        assert_eq!(gone, vec![(0, "Could not save".into())]);
    }

    #[test]
    fn the_sheet_shows_before_and_each_change_in_order() {
        let toast = |shade| with(blank(), 100, 64, 128, 32, shade);
        let sheet = reel(&[blank(), toast(10), toast(20), blank()]).clip(0).unwrap().sheet(8);
        assert_eq!(sheet.times, vec![0, 100, 200]);
        assert_eq!(sheet.bgra.len(), sheet.w * sheet.h * 4);
        // A wide strip goes one frame per row.
        assert_eq!(sheet.h, 4 * 32 + 3 * GAP);
        for (row, shade) in [WHITE, 10, 20, WHITE].iter().enumerate() {
            assert_eq!(sheet.bgra[(row * (32 + GAP) * sheet.w + 10) * 4], *shade, "row {row}");
        }
    }

    #[test]
    fn a_long_clip_is_thinned_but_ends_on_the_newest_change() {
        let toast = |i: usize| with(blank(), 100, 64, 128, 32, 40 + i as u8);
        let frames: Vec<_> = std::iter::once(blank()).chain((0..20).map(toast)).collect();
        let sheet = reel(&frames).clip(0).unwrap().sheet(5);
        assert_eq!(sheet.times.len(), 4);
        assert_eq!(*sheet.times.last().unwrap(), 1900);
    }

    #[test]
    fn a_resize_starts_over_and_old_marks_still_work() {
        let mut reel = reel(&[blank(), with(blank(), 0, 0, 128, 64, 10)]);
        reel.offer(500, 64, 64, vec![0; 64 * 64 * 4]);
        assert!(reel.clip(0).is_none());
        assert_eq!(reel.cursor(), 1);
    }
}

/// What Linux and Windows watch: the whole screen, fed by their own capture.
#[cfg(not(target_os = "macos"))]
mod eye {
    use super::{reel, watched, Instant, ALL};
    use std::time::Duration;

    /// Between two looks. Linux reads pixels only when the server says they
    /// moved. Windows has to read and compare.
    const EVERY: Duration = Duration::from_millis(if cfg!(windows) { 100 } else { 50 });

    #[cfg(target_os = "linux")]
    fn grab(first: bool) -> Option<(u32, u32, Vec<u8>)> {
        crate::linux::x11::next_frame(first)
    }

    #[cfg(windows)]
    fn grab(_: bool) -> Option<(u32, u32, Vec<u8>)> {
        let v = crate::desktop::virtual_rect();
        let shot = crate::capture::capture_region_bgra(v.left, v.top, v.w().max(1), v.h().max(1))?;
        Some((shot.width, shot.height, shot.bgra))
    }

    pub(super) fn run() {
        let started = Instant::now();
        let mut first = true;
        let mut asked = None::<Instant>;
        let mut private = false;
        loop {
            if asked.is_none_or(|at| at.elapsed() >= Duration::from_secs(1)) {
                asked = Some(Instant::now());
                private = crate::privacy::global().check_visible_windows_sensitive().is_some();
            }
            {
                let mut w = watched();
                if Instant::now() >= w.until || crate::interrupt::global().is_aborted() {
                    reel().forget();
                    w.running = false;
                    return;
                }
            }
            // A password manager or a private window is never watched.
            if private {
                reel().forget();
                first = true;
            } else if let Some((w, h, frame)) = grab(first) {
                first = false;
                let mut reel = reel();
                reel.offer(started.elapsed().as_millis() as u64, w as usize, h as usize, frame);
                reel.of = ALL;
            }
            std::thread::sleep(EVERY);
        }
    }
}

/// What Linux and Windows tell and show of the moments between two looks.
#[cfg(not(target_os = "macos"))]
pub mod screen {
    use super::{account, holds, mark, picture, since, watch, ALL};
    use base64::Engine;
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    /// Where the last action began, for a replay.
    static FROM: AtomicU64 = AtomicU64::new(0);
    /// Told up to here, so nothing is said twice and nothing is missed.
    static HEARD: AtomicU64 = AtomicU64::new(0);

    /// Before an action: be watching, with a first picture to compare against.
    pub async fn begin() {
        watch(ALL);
        for _ in 0..20 {
            if holds(ALL) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        FROM.store(mark(), Ordering::Relaxed);
    }

    /// One line, only when something showed and went since the last time.
    pub async fn told() -> Option<String> {
        let from = HEARD.load(Ordering::Relaxed);
        let (passed, next) = tokio::task::spawn_blocking(move || { let (clip, next) = since(from); (clip.is_some_and(|c| c.flashed()), next) }).await.ok()?;
        HEARD.store(next, Ordering::Relaxed);
        passed.then(|| "Something showed and went since your last look. Screenshot action=replay shows it.".into())
    }

    /// The frames since the last action began, or of the next `seconds`.
    pub async fn show(seconds: Option<f64>, images: bool) -> Vec<Value> {
        if let Some(seconds) = seconds {
            begin().await;
            let mut left = seconds.clamp(0.5, 60.0);
            while left > 0.0 {
                tokio::time::sleep(Duration::from_secs_f64(left.min(5.0))).await;
                left -= 5.0;
                watch(ALL);
            }
        }
        let from = FROM.load(Ordering::Relaxed);
        let shown = tokio::task::spawn_blocking(move || picture(from)).await.ok().flatten();
        match shown.filter(|_| images) {
            Some((jpeg, caption)) => vec![
                json!({"type": "text", "text": caption}),
                json!({"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(jpeg), "mimeType": "image/jpeg"}),
            ],
            None => vec![json!({"type": "text", "text": account()})],
        }
    }
}
