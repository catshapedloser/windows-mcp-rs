//! Scoped ScreenCaptureKit stream for a single model instruction. Nothing is
//! placed on disk or in the desktop vision ring. Capture starts at dispatch,
//! before provider latency. Only an explicit watch can push later changes.
#[path = "motion.rs"]
mod motion;
#[path = "signal.rs"]
mod signal;
use super::context_access::{private_text, Task};
use crate::{
    interrupt, mac, privacy,
    vision_ring::{zeroize_slice, AlignedBgra},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use sha2::{Digest, Sha256};
use signal::{Scene, Trigger};
use std::{
    ffi::c_void,
    ptr::NonNull,
    sync::Arc,
    time::{Duration, Instant},
};

const MAX_BYTES: usize = 1152 * 864 * 4;
const LIMIT: u8 = 6;
type Outcome<T> = Result<T, &'static str>;
unsafe extern "C" {
    fn cp_window_start(window: u32, pid: i32) -> *mut c_void;
    fn cp_window_read(
        ptr: *mut c_void,
        after: u64,
        wait_ms: u32,
        out: *mut u8,
        cap: usize,
        w: *mut u32,
        h: *mut u32,
        sequence: *mut u64,
    ) -> i32;
    fn cp_window_cancel(ptr: *mut c_void);
    fn cp_window_close(ptr: *mut c_void);
}

struct Source(NonNull<c_void>);
// The native stream serializes its retained CVPixelBuffers with a mutex.
// The sole reader is the current turn. Cancellation can wake it from any queue.
// An Arc keeps the Objective-C object alive until the last copied frame exits.
unsafe impl Send for Source {}
unsafe impl Sync for Source {}
impl Drop for Source {
    fn drop(&mut self) {
        unsafe { cp_window_close(self.0.as_ptr()) }
    }
}
struct Frame {
    sequence: u64,
    width: u32,
    height: u32,
    pixels: AlignedBgra,
}
impl Source {
    fn read(&self, after: u64, until: Instant) -> Outcome<Option<Frame>> {
        let mut pixels = AlignedBgra::new_zeroed(MAX_BYTES);
        let mut w = 0;
        let mut h = 0;
        let mut seq = 0;
        let wait = until
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(1800) as u32;
        let result = unsafe {
            cp_window_read(
                self.0.as_ptr(),
                after,
                wait,
                pixels.as_mut_slice().as_mut_ptr(),
                MAX_BYTES,
                &mut w,
                &mut h,
                &mut seq,
            )
        };
        if result == 0 {
            return Ok(None);
        }
        if result != 1 || seq <= after || !(1..=1152).contains(&w) || !(1..=864).contains(&h) {
            pixels.zeroize_all();
            return Err(match result {
                -4 | -10 => "macOS interrupted window capture",
                -5 => "The display went blank",
                -11 => "macOS stopped sharing the window",
                -6 | -9 => "The shared app moved to the background",
                -7 => "macOS denied access to the selected window",
                -8 => "The requested window isn't on screen",
                _ => "The chosen window stopped sharing",
            });
        }
        pixels.truncate((w * h * 4) as usize);
        Ok(Some(Frame {
            sequence: seq,
            width: w,
            height: h,
            pixels,
        }))
    }
}
impl Drop for Frame {
    fn drop(&mut self) {
        self.pixels.zeroize_all()
    }
}
fn selected(window: (u32, i32)) -> Option<mac::ax::Rect> {
    if interrupt::global().is_aborted() || super::availability::require_desktop().is_err() {
        return None;
    }
    let w = mac::sys::focused_window_light()?;
    ((w.id, w.pid) == window
        && !w.rect.empty()
        && privacy::global().match_sensitive_name(&w.app).is_none()
        && privacy::global().match_sensitive_name(&w.title).is_none())
    .then_some(w.rect)
}
fn screen_ok(window: (u32, i32)) -> bool {
    selected(window).is_some()
}
impl Frame {
    fn read_text(&self, window: (u32, i32)) -> Outcome<(String, Vec<[i32; 4]>)> {
        let bounds = selected(window).ok_or("Keep the selected window in front to share it.")?;
        let sx = f64::from(bounds.w()) / f64::from(self.width);
        let sy = f64::from(bounds.h()) / f64::from(self.height);
        // Local placement hints. Only the geometry is returned to the HUD,
        // never a transcription or a screenshot in a receipt.
        let mut avoid = vec![[bounds.left, bounds.top, bounds.w(), bounds.h()]];
        // Independently check rasterized content. A canvas, image or slide
        // can contain private text missing from the accessibility tree.
        let text = mac::look::run_ocr_inprocess_json(
            self.pixels.as_slice(),
            self.width,
            self.height,
            self.width * 4,
            false,
        )
        .map_err(|_| "Cannot check this frame for private text")?;
        let lines = serde_json::from_str::<Vec<mac::look::OcrLine>>(&text);
        zeroize_slice(&mut text.into_bytes());
        let mut optical = String::new();
        for line in lines.map_err(|_| "Cannot check the text in this view")? {
            if avoid.len() < 49 && line.w > 0 && line.h > 0 {
                avoid.push([
                    bounds.left + (f64::from(line.x) * sx).round() as i32,
                    bounds.top + (f64::from(line.y) * sy).round() as i32,
                    (f64::from(line.w) * sx).ceil() as i32,
                    (f64::from(line.h) * sy).ceil() as i32,
                ]);
            }
            optical.push_str(&line.text);
            optical.push('\n');
        }
        // Inspect the decoded words, not a JSON representation with keys and
        // geometry between each pair. Limit the transcript after checking it.
        if private_text(&optical) {
            zeroize_slice(&mut optical.into_bytes());
            return Err("Private text in this window");
        }
        if !screen_ok(window) {
            return Err("The shared window changed");
        }
        Ok((optical, avoid))
    }
    fn encode(&self, optical: String, avoid: Vec<[i32; 4]>) -> Outcome<Sample> {
        let mut bytes = mac::ffi::encode_bgra_to_jpeg(
            self.pixels.as_slice(),
            self.width,
            self.height,
            self.width,
            0.80,
        )
        .ok_or("Cannot prepare this window")?;
        let result = if bytes.len() <= 1_500_000 {
            let mut url = String::with_capacity(32 + bytes.len() * 4 / 3);
            url.push_str("data:image/jpeg;base64,");
            STANDARD.encode_string(&bytes, &mut url);
            Ok(Sample {
                sequence: self.sequence,
                url,
                words: optical.chars().take(1200).collect(),
                avoid,
            })
        } else {
            Err("Window image exceeds the transfer limit")
        };
        zeroize_slice(&mut bytes);
        zeroize_slice(&mut optical.into_bytes());
        result
    }
}

#[derive(Default)]
struct Cursor {
    motion: motion::Motion,
    previous_scene: Option<Scene>,
    after: u64,
    previous: Option<[u8; 32]>,
    sent: u8,
}
pub struct Sample {
    pub sequence: u64,
    pub url: String,
    pub words: String,
    pub avoid: Vec<[i32; 4]>,
}
pub struct Delivery {
    pub images: Vec<Sample>,
    pub live: bool,
    pub delivered: u8,
    pub elapsed_ms: u128,
}
impl Cursor {
    fn take(
        &mut self,
        source: &Source,
        window: (u32, i32),
        live: bool,
        waiting: bool,
        trigger: Option<Trigger>,
        expires: Instant,
    ) -> Outcome<Delivery> {
        let began = Instant::now();
        let limit = if live { LIMIT } else { 1 };
        let first_batch = self.after == 0;
        let mut images = Vec::with_capacity(1);
        let until = if trigger.is_some() {
            expires
        } else {
            (began + Duration::from_millis(if first_batch { 1450 } else { 1000 })).min(expires)
        };
        while self.sent < limit && Instant::now() <= until {
            if !screen_ok(window) {
                return Err("The selected window lost focus. Bring it forward to share it.");
            }
            let cutoff = if self.motion.pending() {
                until.min(Instant::now() + Duration::from_millis(180))
            } else if trigger.is_some() {
                until.min(Instant::now() + Duration::from_millis(450))
            } else {
                until
            };
            let raw;
            let frame = if let Some(frame) = source.read(self.after, cutoff)? {
                self.after = frame.sequence;
                if trigger.is_some() {
                    // A conditional read only samples the latest surface. No
                    // image encoding, network queues or blanket UI snapshots.
                    raw = frame;
                    &raw
                } else {
                    let Some(candidate) = self.motion.inspect(frame)? else {
                        std::thread::sleep(Duration::from_millis(36));
                        continue;
                    };
                    candidate
                }
            } else if trigger.is_some() {
                continue;
            } else if let Some(settled) = self.motion.settled() {
                settled
            } else {
                break;
            };
            let sig: [u8; 32] = Sha256::digest(frame.pixels.as_slice()).into();
            if self.previous == Some(sig) {
                std::thread::sleep(Duration::from_millis(36));
                continue;
            }
            let (text, avoid) = frame.read_text(window)?;
            if waiting {
                let scene = Scene::observe(window, &text)?;
                if let Some(event) = trigger.as_ref() {
                    let before = self
                        .previous_scene
                        .as_ref()
                        .ok_or("The initial view ended.")?;
                    if !event.matches(before, &scene) {
                        zeroize_slice(&mut text.into_bytes());
                        // Bound expensive local recognition even under a
                        // sustained 60 fps stream. The native layer keeps
                        // just the newest frame throughout this interval.
                        std::thread::sleep(Duration::from_millis(170));
                        continue;
                    }
                }
                self.previous_scene = Some(scene);
            }
            let sample = frame.encode(text, avoid)?;
            self.motion.delivered();
            images.push(sample);
            self.previous = Some(sig);
            self.sent += 1;
            // Deliver immediately. The latest changed buffer will be available
            // on the next read, including changes made during provider startup.
            break;
        }
        Ok(Delivery {
            images,
            live,
            delivered: self.sent,
            elapsed_ms: began.elapsed().as_millis(),
        })
    }
}

pub struct WindowFeed {
    window: (u32, i32),
    source: Arc<Source>,
    cursor: Cursor,
    live: bool,
    expires: Instant,
    // A provider message can win select! in the middle of a read. Retain
    // one reader across those cancellations so we never spawn duplicates.
    pending: Option<tokio::task::JoinHandle<(Cursor, Outcome<Delivery>)>>,
}
impl WindowFeed {
    pub fn start(scope: &Task) -> Option<Self> {
        if !scope.wants_pixels() {
            return None;
        }
        let window = scope.window()?;
        if !screen_ok(window) {
            return None;
        }
        let raw = NonNull::new(unsafe { cp_window_start(window.0, window.1) })?;
        Some(Self {
            window,
            source: Arc::new(Source(raw)),
            cursor: Cursor::default(),
            live: scope.watches_window(),
            expires: Instant::now() + Duration::from_secs(30),
            pending: None,
        })
    }
    pub fn deadline(&self) -> tokio::time::Instant {
        self.expires.into()
    }
    pub fn exhausted(&self) -> bool {
        self.cursor.sent >= (if self.live { LIMIT } else { 1 }) || Instant::now() >= self.expires
    }
    pub async fn frames(&mut self, scope: &Task) -> Outcome<Delivery> {
        self.read(scope, None).await
    }
    pub async fn next_event(&mut self, scope: &Task, value: &str) -> Outcome<Delivery> {
        if !scope.awaits_change()
            || !self.live
            || self.cursor.previous_scene.is_none()
            || self.pending.is_some()
        {
            return Err("No conditional watch for this window.");
        }
        let trigger = Trigger::parse(value)?;
        tokio::time::timeout_at(self.deadline(), self.read(scope, Some(trigger)))
            .await
            .map_err(|_| "The view expired before I could see that change.")?
    }
    async fn read(&mut self, scope: &Task, trigger: Option<Trigger>) -> Outcome<Delivery> {
        if self.exhausted() || !scope.wants_pixels() || scope.window() != Some(self.window) {
            return Err("The requested view ended");
        }
        let handle = self.pending.get_or_insert_with(|| {
            let source = self.source.clone();
            let window = self.window;
            let mut cursor = std::mem::take(&mut self.cursor);
            let waiting = scope.awaits_change();
            let live = self.live;
            let expires = self.expires;
            tokio::task::spawn_blocking(move || {
                let result = cursor.take(&source, window, live, waiting, trigger, expires);
                (cursor, result)
            })
        });
        let read = handle.await;
        self.pending.take();
        let (cursor, result) = read.map_err(|_| "Cannot read this view")?;
        self.cursor = cursor;
        if Instant::now() >= self.expires {
            return Err("The requested view expired");
        }
        result
    }
}
impl Drop for WindowFeed {
    fn drop(&mut self) {
        unsafe { cp_window_cancel(self.source.0.as_ptr()) }
        if let Some(handle) = self.pending.take() {
            handle.abort()
        }
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires the signed synthetic InspectionBoard window and an idle Mac"]
    async fn inspection_pair() {
        use std::{env, fs, path::PathBuf};
        let dir = PathBuf::from(env::var_os("PILOT_TEST_BOARD").unwrap());
        let pid: i32 = env::var("PILOT_LIMIT_WINDOW_PID").unwrap().parse().unwrap();
        let w = mac::sys::focused_window_light().unwrap();
        assert_eq!(w.pid, pid);
        assert_eq!(w.title, "Inspection board");
        let mut task = Task::new("watch this window as it changes");
        task.bind(w.id, pid);
        let mut feed = WindowFeed::start(&task).expect("start stream for owned board");
        fs::write(dir.join("change"), b"next").unwrap();
        tokio::time::sleep(Duration::from_millis(1150)).await;
        let mut batch = feed.frames(&task).await.unwrap();
        assert_eq!(
            batch.images.len(),
            1,
            "first frame without waiting for a pair"
        );
        let newest = feed.frames(&task).await.unwrap();
        assert_eq!(newest.images.len(), 1);
        batch.images.extend(newest.images);
        let expected = fs::read_to_string(dir.join("target")).unwrap();
        let wanted: Vec<_> = expected.split_whitespace().collect();
        assert_eq!(wanted.len(), 2);
        for (ix, sample) in batch.images.into_iter().enumerate() {
            let Sample {
                sequence: seq,
                url: data,
                words,
                avoid,
            } = sample;
            assert!(!avoid.is_empty());
            assert!(words.contains(wanted[ix]), "missing text anchor");
            assert!(screen_ok((w.id, pid)));
            let encoded = STANDARD
                .decode(data.strip_prefix("data:image/jpeg;base64,").unwrap())
                .unwrap();
            fs::write(dir.join(format!("job{ix}.jpg")), &encoded).unwrap();
            let (bytes, width, height) = mac::ffi::decode_image_to_bgra(&encoded).unwrap();
            let optical =
                mac::look::run_ocr_inprocess_json(&bytes, width, height, width * 4, false).unwrap();
            println!(
                "selected frame {seq} {} x {} OCR exact {}",
                width,
                height,
                optical.contains(wanted[ix])
            );
            assert!(
                optical.contains(wanted[ix]),
                "optical content did not match"
            );
        }
        let next = feed.frames(&task).await.unwrap();
        assert!(next.images.is_empty(), "unchanged sample reached the model");
    }
}
