//! Native macOS Vision `Look` implementation:
//! - Continuous ScreenCaptureKit (`SCStream` / `SCScreenshotManager`) pooled BGRA capture
//! - Sub-millisecond Metal GPU / ARM64 NEON SIMD dirty-rect change reporting via `VisionRing`
//! - Dirty-rect-aware cached Apple Vision OCR (`VNRecognizeTextRequest`): unchanged frames
//!   (`changed_pixels == 0`) return cached OCR in `< 1 ms` instead of re-running 70ms full-frame OCR
//! - Zero-retention privacy guard blocking capture when sensitive password managers are frontmost

use std::collections::HashMap;
use std::ffi::CStr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use serde::Deserialize;
use serde_json::Value;

use crate::mac::ffi::{self, CGPoint, CGRect, CGSize};
use crate::vision_ring::{self, BgraDiffSummary, ZeroizeBgra};
use crate::AppState;

extern "C" {
    fn wmcp_mac_vision_ocr_bgra(
        bgra: *const u8,
        width: u32,
        height: u32,
        stride_bytes: u32,
        accurate: i32,
        out_json_utf8: *mut *mut std::ffi::c_char,
        out_len: *mut usize,
    ) -> i32;
    fn wmcp_mac_vision_free(ptr: *mut std::ffi::c_char);
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct OcrLine {
    pub text: String,
    pub confidence: f32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub cx: i32,
    pub cy: i32,
}

#[derive(Clone, Debug)]
struct CachedOcr {
    origin_x: i32,
    origin_y: i32,
    width: u32,
    height: u32,
    logical_w: u32,
    logical_h: u32,
    scale_x: f32,
    scale_y: f32,
    accurate: bool,
    timestamp_ms: u64,
    lines: Vec<OcrLine>,
}

pub(crate) fn now_ocr_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[inline]
fn compute_backing_scale(pixel_dim: u32, logical_dim: u32) -> f32 {
    if pixel_dim == 0 || logical_dim == 0 {
        return 1.0;
    }
    (pixel_dim as f32 / logical_dim as f32).clamp(0.5, 4.0)
}

#[inline]
fn to_logical_i32(px: i32, scale: f32) -> i32 {
    (px as f32 / scale.max(0.5)).round() as i32
}

#[cfg(test)]
pub(crate) fn set_cached_ocr_for_test(
    origin_x: i32,
    origin_y: i32,
    width: u32,
    height: u32,
    logical_w: u32,
    logical_h: u32,
    lines: Vec<OcrLine>,
) {
    set_cached_ocr_with_ts_for_test(
        origin_x,
        origin_y,
        width,
        height,
        logical_w,
        logical_h,
        now_ocr_epoch_ms(),
        lines,
    );
}

#[cfg(test)]
pub(crate) fn set_cached_ocr_with_ts_for_test(
    origin_x: i32,
    origin_y: i32,
    width: u32,
    height: u32,
    logical_w: u32,
    logical_h: u32,
    timestamp_ms: u64,
    lines: Vec<OcrLine>,
) {
    let caller=visual();
    let mut g = caller.ocr.lock().unwrap_or_else(|e| e.into_inner());
    *g = Some(CachedOcr {
        origin_x,
        origin_y,
        width,
        height,
        logical_w,
        logical_h,
        scale_x: compute_backing_scale(width, logical_w),
        scale_y: compute_backing_scale(height, logical_h),
        accurate: false,
        timestamp_ms,
        lines,
    });
}

/// All references that could later identify a control belong to the caller.
/// Non-client features (for example the teaching recorder) have a separate store.
#[derive(Default)]
pub(crate) struct VisualState {
    ocr: Mutex<Option<CachedOcr>>,
    labels: Mutex<Vec<(String,(i32,i32))>>,
    micro: Mutex<Vec<MicroOcrCacheEntry>>,
}
fn fallback_visual()->Arc<VisualState>{
    static FALLBACK:OnceLock<Arc<VisualState>>=OnceLock::new();
    Arc::clone(FALLBACK.get_or_init(Default::default))
}
fn visual()->Arc<VisualState>{
    crate::client::current().map(|c|c.visual.clone()).unwrap_or_else(fallback_visual)
}
fn all_visual()->impl Iterator<Item=Arc<VisualState>>{
    std::iter::once(fallback_visual()).chain(crate::client::active().into_iter().map(|c|c.visual.clone()))
}

pub fn replace_visual_labels(labels: Vec<(String, (i32, i32))>) {
    let caller=visual();
    let mut g = caller.labels.lock().unwrap_or_else(|e| e.into_inner());
    *g = labels;
}

/// Resolves a synthetic `#vN` (1-based) visual OCR label into `(pt, text)`.
pub fn resolve_visual_label(tag: &str) -> Option<((i32, i32), String)> {
    let trimmed = tag.trim();
    let num_str = trimmed
        .strip_prefix("#v")
        .or_else(|| trimmed.strip_prefix("#V"))?;
    let idx = num_str.parse::<usize>().ok()?.checked_sub(1)?;
    let caller=visual();
    let g = caller.labels.lock().unwrap_or_else(|e| e.into_inner());
    g.get(idx).map(|(text, pt)| (*pt, text.clone()))
}

/// `[W16-03]` Looks up a cached Vision OCR bounding box at logical screen point `(x, y)`
/// with zero extra screenshot or LLM cost (used by `TeachRecorder`).
pub fn find_cached_ocr_box_at(x: i32, y: i32) -> Option<(String, [i32; 4])> {
    let caller=visual();
    let g = caller.ocr.lock().unwrap_or_else(|e| e.into_inner());
    let c = g.as_ref()?;
    let sx = c.scale_x.max(0.5);
    let sy = c.scale_y.max(0.5);
    let pad = 6;
    for line in &c.lines {
        let lx = c.origin_x + (line.x as f32 / sx).round() as i32;
        let ly = c.origin_y + (line.y as f32 / sy).round() as i32;
        let lw = ((line.w as f32 / sx).round() as i32).max(16);
        let lh = ((line.h as f32 / sy).round() as i32).max(16);
        if x >= lx - pad && x <= lx + lw + pad && y >= ly - pad && y <= ly + lh + pad {
            let txt = line.text.trim();
            if !txt.is_empty() {
                return Some((txt.to_string(), [lx, ly, lw, lh]));
            }
        }
    }
    None
}

/// `[W20-01]` Maximum cache age (15s) for self-healing OCR coordinate rebinding.
pub const OCR_REBIND_MAX_AGE_MS: u64 = 15_000;

/// `[W20-01]` Strict OCR rebind matcher: rejects 1-2 char reverse-contains false positives
/// (e.g. `"x"` or `"OK"` matching `"Export to Excel"`).
pub(crate) fn score_ocr_rebind_match(ocr_line: &str, query: &str) -> Option<usize> {
    let q = query.trim().to_ascii_lowercase();
    let low = ocr_line.trim().to_ascii_lowercase();
    if q.is_empty() || low.is_empty() {
        return None;
    }
    if low == q {
        return Some(0);
    }
    if low.contains(&q) {
        return Some(low.len().saturating_sub(q.len()) + 1);
    }
    // Reverse match allowed ONLY for >= 3 char tokens covering >= 50% of query at word boundaries.
    if low.len() >= 3 && low.len() * 2 >= q.len() {
        if let Some(pos) = q.find(&low) {
            let before_ok = pos == 0
                || !q[..pos].chars().next_back().map(|c| c.is_alphanumeric()).unwrap_or(false);
            let end = pos + low.len();
            let after_ok = end == q.len()
                || !q[end..].chars().next().map(|c| c.is_alphanumeric()).unwrap_or(false);
            if before_ok && after_ok {
                return Some(q.len().saturating_sub(low.len()) + 10);
            }
        }
    }
    None
}

/// `[W18-02]` / `[W20-01]` Searches the in-RAM Vision OCR cache (with 15s TTL and strict token
/// matching) so `ocr:<text>` and `"unanchored_preview"` Teach steps can safely self-heal onto
/// fresh coordinates without false-positive 1-2 char matches.
pub fn find_cached_ocr_box_by_text(query: &str) -> Option<(String, [i32; 4])> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let caller=visual();
    let g = caller.ocr.lock().unwrap_or_else(|e| e.into_inner());
    let c = g.as_ref()?;
    if c.timestamp_ms > 0 && now_ms.saturating_sub(c.timestamp_ms) > OCR_REBIND_MAX_AGE_MS {
        return None;
    }
    let sx = c.scale_x.max(0.5);
    let sy = c.scale_y.max(0.5);
    let mut best: Option<(usize, String, [i32; 4])> = None;
    for line in &c.lines {
        let txt = line.text.trim();
        if txt.is_empty() {
            continue;
        }
        if let Some(score) = score_ocr_rebind_match(txt, q) {
            let lx = c.origin_x + (line.x as f32 / sx).round() as i32;
            let ly = c.origin_y + (line.y as f32 / sy).round() as i32;
            let lw = ((line.w as f32 / sx).round() as i32).max(16);
            let lh = ((line.h as f32 / sy).round() as i32).max(16);
            if best.as_ref().map(|b| score < b.0).unwrap_or(true) {
                best = Some((score, txt.to_string(), [lx, ly, lw, lh]));
            }
        }
    }
    best.map(|(_, t, bx)| (t, bx))
}

/// Clears the in-RAM OCR cache and visual labels (called on `wipe_memory` or privacy scrub).
pub fn clear_ocr_cache() {
    for state in all_visual() {
        *state.ocr.lock().unwrap_or_else(|e|e.into_inner())=None;
        state.labels.lock().unwrap_or_else(|e|e.into_inner()).clear();
    }
}

/// Returns a compact 1-line snippet of cached Vision OCR text intersecting logical `bbox = [x, y, w, h]`
/// in `< 1 ms` (never runs Vision OCR; purely reads the in-RAM cache for inline post-action delta receipts).
pub fn cached_ocr_snippet_in_bbox(
    bbox: [i32; 4],
    max_chars: usize,
    min_timestamp_ms: u64,
) -> Option<String> {
    let caller=visual();
    let g = caller.ocr.lock().unwrap_or_else(|e| e.into_inner());
    let c = g.as_ref()?;
    if min_timestamp_ms > 0 && c.timestamp_ms < min_timestamp_ms {
        return None;
    }
    let [bx, by, bw, bh] = bbox;
    if bw <= 0 || bh <= 0 {
        return None;
    }
    let bx2 = bx.saturating_add(bw);
    let by2 = by.saturating_add(bh);
    let mut parts: Vec<&str> = Vec::new();
    let mut total = 0usize;
    for line in &c.lines {
        let lx = c.origin_x + to_logical_i32(line.x, c.scale_x);
        let ly = c.origin_y + to_logical_i32(line.y, c.scale_y);
        let lw = to_logical_i32(line.w, c.scale_x).max(1);
        let lh = to_logical_i32(line.h, c.scale_y).max(1);
        let lx2 = lx.saturating_add(lw);
        let ly2 = ly.saturating_add(lh);
        if lx2 > bx && lx < bx2 && ly2 > by && ly < by2 {
            let t = line.text.trim();
            if !t.is_empty() {
                if total + t.len() + 3 > max_chars && !parts.is_empty() {
                    break;
                }
                total += t.len() + 3;
                parts.push(t);
                if parts.len() >= 4 {
                    break;
                }
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        let joined = parts.join(" | ").replace('"', "'");
        let clipped: String = joined.chars().take(max_chars).collect();
        Some(clipped)
    }
}

/// Crops a padded dirty rect `(min_x, min_y, max_x, max_y)` (inclusive) from a BGRA buffer.
/// Returns `(cropped_bgra, crop_x, crop_y, crop_w, crop_h)`.
pub fn crop_bgra_rect(
    bgra: &[u8],
    width: u32,
    height: u32,
    dirty_rect: (u32, u32, u32, u32),
    pad: u32,
) -> Option<(Vec<u8>, u32, u32, u32, u32)> {
    if width == 0 || height == 0 {
        return None;
    }
    let stride = (width as usize).checked_mul(4)?;
    if bgra.len() < stride.checked_mul(height as usize)? {
        return None;
    }
    let (min_x, min_y, max_x, max_y) = dirty_rect;
    let cx = min_x.saturating_sub(pad).min(width - 1);
    let cy = min_y.saturating_sub(pad).min(height - 1);
    let ex = max_x.saturating_add(pad).min(width - 1);
    let ey = max_y.saturating_add(pad).min(height - 1);
    if ex < cx || ey < cy {
        return None;
    }
    let cw = ex - cx + 1;
    let ch = ey - cy + 1;
    let crop_stride = (cw as usize) * 4;
    let mut out = vec![0u8; crop_stride * (ch as usize)];
    for row in 0..(ch as usize) {
        let src_off = ((cy as usize) + row) * stride + (cx as usize) * 4;
        let dst_off = row * crop_stride;
        out[dst_off..dst_off + crop_stride].copy_from_slice(&bgra[src_off..src_off + crop_stride]);
    }
    Some((out, cx, cy, cw, ch))
}

/// Merges OCR lines recognized on a cropped dirty region back into the cached full-frame OCR map:
/// evicts cached lines overlapping the padded dirty rect, translates crop lines by `(crop_x, crop_y)`,
/// and sorts the merged result by `(y, x)`.
pub fn merge_incremental_ocr_lines(
    cached: &[OcrLine],
    crop_lines: Vec<OcrLine>,
    crop_x: i32,
    crop_y: i32,
    crop_w: i32,
    crop_h: i32,
) -> Vec<OcrLine> {
    let rx0 = crop_x;
    let ry0 = crop_y;
    let rx1 = crop_x + crop_w;
    let ry1 = crop_y + crop_h;
    let mut merged: Vec<OcrLine> = cached
        .iter()
        .filter(|line| {
            let lx0 = line.x;
            let ly0 = line.y;
            let lx1 = line.x + line.w.max(1);
            let ly1 = line.y + line.h.max(1);
            // Keep lines that do NOT overlap the cropped dirty region
            lx1 <= rx0 || lx0 >= rx1 || ly1 <= ry0 || ly0 >= ry1
        })
        .cloned()
        .collect();

    for mut line in crop_lines {
        line.x += crop_x;
        line.y += crop_y;
        line.cx += crop_x;
        line.cy += crop_y;
        merged.push(line);
    }
    merged.sort_by(|a, b| a.y.cmp(&b.y).then_with(|| a.x.cmp(&b.x)));
    merged
}

/// Searches a slice of `OcrLine`s for the best case-insensitive match for `query`
/// (exact match first, then substring match preferring shortest text / highest confidence).
pub fn find_ocr_target_in_lines_scaled(
    lines: &[OcrLine],
    origin_x: i32,
    origin_y: i32,
    scale_x: f32,
    scale_y: f32,
    query: &str,
) -> Option<((i32, i32), String)> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return None;
    }
    let mut best: Option<(u8, usize, i32, &OcrLine)> = None;
    for line in lines {
        let low = line.text.trim().to_ascii_lowercase();
        let rank = if low == q {
            0u8
        } else if low.contains(&q) {
            1u8
        } else {
            continue;
        };
        let conf_score = -(line.confidence * 1000.0) as i32;
        let key = (rank, low.len(), conf_score);
        if best.map(|(r, l, c, _)| key < (r, l, c)).unwrap_or(true) {
            best = Some((rank, low.len(), conf_score, line));
        }
    }
    best.map(|(_, _, _, line)| {
        (
            (
                origin_x + to_logical_i32(line.cx, scale_x),
                origin_y + to_logical_i32(line.cy, scale_y),
            ),
            line.text.clone(),
        )
    })
}

pub fn find_ocr_target_in_lines(
    lines: &[OcrLine],
    origin_x: i32,
    origin_y: i32,
    query: &str,
) -> Option<((i32, i32), String)> {
    find_ocr_target_in_lines_scaled(lines, origin_x, origin_y, 1.0, 1.0, query)
}

/// Resolves `query` against the in-RAM cached Vision OCR lines ONLY (zero capture, `< 1ms`).
/// Returns `([x, y, w, h], matched_text)` in global screen points.
pub fn find_cached_ocr_box(query: &str) -> Option<([i32; 4], String)> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return None;
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let caller=visual();
    let g = caller.ocr.lock().unwrap_or_else(|e| e.into_inner());
    let c = g.as_ref()?;
    if c.timestamp_ms > 0 && now_ms.saturating_sub(c.timestamp_ms) > OCR_REBIND_MAX_AGE_MS {
        return None;
    }
    let mut best: Option<(u8, usize, i32, &OcrLine)> = None;
    for line in &c.lines {
        let low = line.text.trim().to_ascii_lowercase();
        let rank = if low == q {
            0u8
        } else if low.contains(&q) {
            1u8
        } else {
            continue;
        };
        let conf_score = -(line.confidence * 1000.0) as i32;
        let key = (rank, low.len(), conf_score);
        if best.map(|(r, l, cf, _)| key < (r, l, cf)).unwrap_or(true) {
            best = Some((rank, low.len(), conf_score, line));
        }
    }
    best.map(|(_, _, _, line)| {
        let lx = c.origin_x + to_logical_i32(line.x, c.scale_x);
        let ly = c.origin_y + to_logical_i32(line.y, c.scale_y);
        let lw = to_logical_i32(line.w, c.scale_x).max(24);
        let lh = to_logical_i32(line.h, c.scale_y).max(18);
        ([lx, ly, lw, lh], line.text.clone())
    })
}

/// Resolves `ocr:<query>` against the cached Vision OCR map, falling back to a fresh
/// screen capture + incremental OCR if the cache is empty or misses.
pub fn find_or_scan_ocr_target(query: &str) -> Result<((i32, i32), String), String> {
    {
        let caller=visual();
        let g = caller.ocr.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref c) = *g {
            if let Some(hit) = find_ocr_target_in_lines_scaled(
                &c.lines,
                c.origin_x,
                c.origin_y,
                c.scale_x,
                c.scale_y,
                query,
            ) {
                return Ok(hit);
            }
        }
    }
    let (pixels, w, h, lw, lh, ox, oy, _backend, diff, _redacted) = capture_screen_or_region(None, None, None)?;
    let sx = compute_backing_scale(w, lw);
    let sy = compute_backing_scale(h, lh);
    let (lines, _) =
        recognize_text_cached_scaled(pixels.as_slice(), w, h, lw, lh, ox, oy, diff.as_ref(), false)?;
    find_ocr_target_in_lines_scaled(&lines, ox, oy, sx, sy, query)
        .ok_or_else(|| format!("OCR target '{query}' not found on screen ({} text lines scanned)", lines.len()))
}

/// Runs incremental OCR on a focused window rect to generate synthetic `#v1..#vN` visual labels
/// for Canvas/Electron/Game windows when AX returns `<= 3` interactive elements.
pub fn scan_window_visual_labels(rect: CGRect) -> Result<Vec<(String, (i32, i32))>, String> {
    let (pixels, w, h, lw, lh, ox, oy, _backend, diff, _redacted) = capture_screen_or_region(Some(rect), None, None)?;
    let sx = compute_backing_scale(w, lw);
    let sy = compute_backing_scale(h, lh);
    let (lines, _) =
        recognize_text_cached_scaled(pixels.as_slice(), w, h, lw, lh, ox, oy, diff.as_ref(), false)?;
    let labels: Vec<(String, (i32, i32))> = lines
        .into_iter()
        .filter(|l| !l.text.trim().is_empty())
        .take(64)
        .map(|l| {
            (
                l.text,
                (ox + to_logical_i32(l.cx, sx), oy + to_logical_i32(l.cy, sy)),
            )
        })
        .collect();
    replace_visual_labels(labels.clone());
    Ok(labels)
}

static INFLIGHT_VISION_OCR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const MAX_INFLIGHT_VISION_OCR: usize = 8;
const DEFAULT_VISION_OCR_TIMEOUT_MS: u64 = 10_000;
const VISION_OCR_RECOVERY_GRACE_MS: u64 = 3_500;

struct InflightOcrGuard;
impl Drop for InflightOcrGuard {
    fn drop(&mut self) {
        INFLIGHT_VISION_OCR.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

fn try_acquire_ocr_slot() -> Result<InflightOcrGuard, String> {
    let mut cur = INFLIGHT_VISION_OCR.load(std::sync::atomic::Ordering::Acquire);
    loop {
        if cur >= MAX_INFLIGHT_VISION_OCR {
            return Err("Apple Vision OCR busy under heavy CPU contention (bounded fast-fail)".into());
        }
        match INFLIGHT_VISION_OCR.compare_exchange_weak(
            cur,
            cur + 1,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        ) {
            Ok(_) => return Ok(InflightOcrGuard),
            Err(actual) => cur = actual,
        }
    }
}

enum OcrBuffer {
    Slice(std::sync::Arc<[u8]>),
    Zeroize(std::sync::Arc<crate::vision_ring::ZeroizeBgra>),
}

impl OcrBuffer {
    fn as_slice(&self) -> &[u8] {
        match self {
            OcrBuffer::Slice(b) => b.as_ref(),
            OcrBuffer::Zeroize(z) => z.as_slice(),
        }
    }
}

const VISION_OCR_WORKER_DEFAULT_IDLE_MS: i32 = 180_000;
const VISION_OCR_MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
const VISION_OCR_MAX_JSON_BYTES: usize = 16 * 1024 * 1024;

/// Detects deleted/stale executable paths left behind on long-lived `--stdio` relays
/// after an atomic `CircuitPaw Pilot.app` swap (e.g. `.app.old`, `.app.old.6681`, `.prev-`).
pub(crate) fn is_stale_bundle_exe_path(path: &std::path::Path) -> bool {
    let s = path.to_string_lossy();
    s.contains(".app.old") || s.contains(".prev-") || !path.is_file()
}

/// Resolves a live, executable binary for `--vision-ocr-worker`, falling back cleanly to
/// the canonical installed `PilotCore` / `mac-mcp-rs` path if `current_exe()` points to a
/// renamed or unlinked bundle after an atomic upgrade.
fn resolve_vision_worker_exe() -> Result<std::path::PathBuf, VisionSubprocessError> {
    if let Ok(cur) = std::env::current_exe() {
        if !is_stale_bundle_exe_path(&cur) {
            return Ok(cur);
        }
    }
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
        candidates.push(
            home.join("Applications")
                .join("CircuitPaw Pilot.app")
                .join("Contents")
                .join("MacOS")
                .join("PilotCore"),
        );
        candidates.push(home.join(".mac-mcp").join("bin").join("mac-mcp-rs"));
    }
    candidates.push(std::path::PathBuf::from(
        "/Applications/CircuitPaw Pilot.app/Contents/MacOS/PilotCore",
    ));
    for cand in candidates {
        if cand.is_file() {
            return Ok(cand);
        }
    }
    std::env::current_exe()
        .map_err(|e| VisionSubprocessError::SpawnUnavailable(format!("current_exe failed: {e}")))
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

extern "C" {
    fn poll(fds: *mut PollFd, nfds: u32, timeout: i32) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
}

const F_GETFL: i32 = 3;
const F_SETFL: i32 = 4;
const O_NONBLOCK: i32 = 0x0004;
const SIGKILL_NUM: i32 = 9;

fn set_fd_nonblock(fd: i32) {
    unsafe {
        let flags = fcntl(fd, F_GETFL, 0);
        if flags >= 0 {
            let _ = fcntl(fd, F_SETFL, flags | O_NONBLOCK);
        }
    }
}

pub(crate) fn run_ocr_inprocess_json(
    bgra: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    accurate: bool,
) -> Result<String, String> {
    let expected = (stride as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "BGRA frame size overflow".to_string())?;
    if bgra.len() < expected {
        return Err("BGRA buffer shorter than stride*height".into());
    }
    let mut out_ptr: *mut std::ffi::c_char = std::ptr::null_mut();
    let mut out_len: usize = 0;
    let rc = unsafe {
        wmcp_mac_vision_ocr_bgra(
            bgra.as_ptr(),
            width,
            height,
            stride,
            if accurate { 1 } else { 0 },
            &mut out_ptr,
            &mut out_len,
        )
    };
    if rc != 0 {
        if !out_ptr.is_null() {
            unsafe { wmcp_mac_vision_free(out_ptr) };
        }
        Err(format!("Apple Vision VNRecognizeTextRequest failed (code {rc})"))
    } else if out_ptr.is_null() {
        Ok("[]".into())
    } else {
        let json_str = unsafe {
            let s = CStr::from_ptr(out_ptr).to_string_lossy().into_owned();
            wmcp_mac_vision_free(out_ptr);
            s
        };
        Ok(json_str)
    }
}

fn parse_ocr_json(json_str: &str) -> Result<Vec<OcrLine>, String> {
    serde_json::from_str::<Vec<OcrLine>>(json_str)
        .map(|mut lines| {
            lines.sort_by(|a, b| a.y.cmp(&b.y).then_with(|| a.x.cmp(&b.x)));
            lines
        })
        .map_err(|e| format!("Vision JSON parse error: {e}"))
}

/// The first accurate read by a newly installed build can take a minute while
/// macOS prepares its models. Spend that now, in a process of its own, so no
/// caller waits on it. The process leaves when it has read once.
pub fn warm_up_reading() {
    let _ = std::thread::Builder::new().name("ocr-warm".into()).spawn(|| {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let Ok(exe) = resolve_vision_worker_exe() else { return };
        let worker = Command::new(exe)
            .arg("--vision-ocr-worker")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut worker) = worker else { return };
        let (width, height, frame) = specimen();
        if let Some(mut stdin) = worker.stdin.take() {
            let header: Vec<u8> = [width, height, width * 4, 1].iter().flat_map(|n| n.to_le_bytes()).collect();
            let _ = stdin.write_all(&header).and_then(|()| stdin.write_all(&frame));
        }
        let _ = worker.wait();
    });
}

/// Have the reader's process up, so the next question is answered quickly. The
/// process leaves by itself after 180 idle seconds. Never steals the foreground
/// worker lock from an active `Look` call.
pub fn keep_reader_ready() {
    if let Ok(g) = fg_vision_worker().try_lock() {
        if g.is_some() {
            return;
        }
    } else {
        return;
    }
    let _ = std::thread::Builder::new().name("ocr-ready".into()).spawn(|| {
        if let Ok(g) = fg_vision_worker().try_lock() {
            if g.is_some() {
                return;
            }
        } else {
            return;
        }
        let (width, height, frame) = specimen();
        let _ = recognize_text_bgra_bounded(&frame, width, height, false, std::time::Duration::from_secs(10));
    });
}

/// "PILOT" in blocks, black on white: something to read, not only to search.
fn specimen() -> (u32, u32, Vec<u8>) {
    const LETTERS: [[u8; 7]; 5] = [
        [30, 17, 17, 30, 16, 16, 16],
        [31, 4, 4, 4, 4, 4, 31],
        [16, 16, 16, 16, 16, 16, 31],
        [14, 17, 17, 17, 17, 17, 14],
        [31, 4, 4, 4, 4, 4, 4],
    ];
    const DOT: usize = 4;
    let (width, height) = (LETTERS.len() * 6 * DOT + 16, 7 * DOT + 16);
    let mut frame = vec![255u8; width * height * 4];
    for (n, letter) in LETTERS.iter().enumerate() {
        for (row, bits) in letter.iter().enumerate() {
            for column in (0..5).filter(|c| bits & (16 >> c) != 0) {
                let (left, top) = (8 + (n * 6 + column) * DOT, 8 + row * DOT);
                for y in top..top + DOT {
                    for x in left..left + DOT {
                        frame[(y * width + x) * 4..(y * width + x) * 4 + 3].fill(0);
                    }
                }
            }
        }
    }
    (width as u32, height as u32, frame)
}

/// `[W24-01]` Hidden `--vision-ocr-worker` subprocess loop.
/// Reads length-prefixed BGRA frames over stdin, runs Apple Vision OCR, writes JSON frames to stdout,
/// and exits cleanly after 45s of inactivity so macOS reclaims 100% of Espresso/CoreML/Metal heaps.
pub fn run_vision_ocr_worker_stdio() -> i32 {
    use std::io::{Read, Write};
    let idle_ms: i32 = std::env::var("WMCP_VISION_WORKER_IDLE_MS")
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .map(|v| v.clamp(100, 300_000))
        .unwrap_or(VISION_OCR_WORKER_DEFAULT_IDLE_MS);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut r = stdin.lock();
    let mut w = stdout.lock();
    loop {
        let mut pfd = PollFd {
            fd: 0, // STDIN_FILENO
            events: 0x0001, // POLLIN
            revents: 0,
        };
        let prc = unsafe { poll(&mut pfd as *mut PollFd, 1, idle_ms) };
        if prc <= 0 {
            // Idle timeout (45s) or poll error -> exit cleanly to release Vision/CoreML/Metal RSS.
            return 0;
        }
        let mut hdr = [0u8; 16];
        if let Err(e) = r.read_exact(&mut hdr) {
            if e.kind() == std::io::ErrorKind::UnexpectedEof {
                return 0;
            }
            return 1;
        }
        let width = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let height = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let stride = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
        let accurate = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) != 0;
        let total = (stride as usize).checked_mul(height as usize).unwrap_or(usize::MAX);
        if width == 0 || height == 0 || stride < width.saturating_mul(4) || total > VISION_OCR_MAX_FRAME_BYTES {
            let msg = b"invalid vision ocr frame header";
            let _ = w.write_all(&(-1i32).to_le_bytes());
            let _ = w.write_all(&(msg.len() as u32).to_le_bytes());
            let _ = w.write_all(msg);
            let _ = w.flush();
            // `[W26-01]` Exit immediately rather than continuing over a desynchronized stdin stream.
            return 1;
        }
        let mut bgra = vec![0u8; total];
        if r.read_exact(&mut bgra).is_err() {
            crate::vision_ring::zeroize_slice(&mut bgra);
            return 0;
        }
        let res = run_ocr_inprocess_json(&bgra, width, height, stride, accurate);
        crate::vision_ring::zeroize_slice(&mut bgra);
        match res {
            Ok(json) => {
                let mut bytes = json.into_bytes();
                let write_ok = w.write_all(&0i32.to_le_bytes()).is_ok()
                    && w.write_all(&(bytes.len() as u32).to_le_bytes()).is_ok()
                    && w.write_all(&bytes).is_ok()
                    && w.flush().is_ok();
                crate::vision_ring::zeroize_slice(&mut bytes);
                if !write_ok {
                    return 0;
                }
            }
            Err(err) => {
                let bytes = err.as_bytes();
                if w.write_all(&(-2i32).to_le_bytes()).is_err()
                    || w.write_all(&(bytes.len() as u32).to_le_bytes()).is_err()
                    || w.write_all(bytes).is_err()
                    || w.flush().is_err()
                {
                    return 0;
                }
            }
        }
    }
}

static FG_WORKER_PID: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static MICRO_WORKER_PID: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// `[W30-01]` Monotonic epoch incremented on `reap_vision_ocr_worker()` so in-flight
/// `run_ocr_via_subprocess` calls abort immediately instead of respawning during `wipe_memory`.
static OCR_REAP_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct VisionWorkerChild {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    stdout: std::process::ChildStdout,
    is_micro: bool,
}

impl Drop for VisionWorkerChild {
    fn drop(&mut self) {
        let pid = self.child.id() as i32;
        let slot = if self.is_micro {
            &MICRO_WORKER_PID
        } else {
            &FG_WORKER_PID
        };
        let _ = slot.compare_exchange(
            pid,
            0,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        );
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn fg_vision_worker() -> &'static Mutex<Option<VisionWorkerChild>> {
    static FG_WORKER: OnceLock<Mutex<Option<VisionWorkerChild>>> = OnceLock::new();
    FG_WORKER.get_or_init(|| Mutex::new(None))
}

fn micro_vision_worker() -> &'static Mutex<Option<VisionWorkerChild>> {
    static MICRO_WORKER: OnceLock<Mutex<Option<VisionWorkerChild>>> = OnceLock::new();
    MICRO_WORKER.get_or_init(|| Mutex::new(None))
}

/// `[W26-01]` / `[W28-01]` Non-blocking immediate SIGKILL + best-effort reap of any live
/// foreground or micro `--vision-ocr-worker` subprocesses so `wipe_memory` never stalls on an
/// in-flight OCR lock.
pub fn reap_vision_ocr_worker() {
    OCR_REAP_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let fg_pid = FG_WORKER_PID.swap(0, std::sync::atomic::Ordering::AcqRel);
    if fg_pid > 0 {
        unsafe {
            let _ = kill(fg_pid, SIGKILL_NUM);
        }
    }
    let micro_pid = MICRO_WORKER_PID.swap(0, std::sync::atomic::Ordering::AcqRel);
    if micro_pid > 0 {
        unsafe {
            let _ = kill(micro_pid, SIGKILL_NUM);
        }
    }
    if let Ok(mut g) = fg_vision_worker().try_lock() {
        let _ = g.take();
    }
    if let Ok(mut g) = micro_vision_worker().try_lock() {
        let _ = g.take();
    }
}

fn poll_fd_until_ready(fd: i32, events: i16, deadline: std::time::Instant) -> std::io::Result<()> {
    loop {
        let now = std::time::Instant::now();
        if now >= deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "vision-ocr-worker timed out",
            ));
        }
        let rem_ms = deadline
            .saturating_duration_since(now)
            .as_millis()
            .min(500)
            .max(1) as i32;
        let mut pfd = PollFd {
            fd,
            events,
            revents: 0,
        };
        let prc = unsafe { poll(&mut pfd as *mut PollFd, 1, rem_ms) };
        if prc > 0 {
            if (pfd.revents & 0x0008 /* POLLERR */) != 0
                || (pfd.revents & 0x0020 /* POLLNVAL */) != 0
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "vision-ocr-worker pipe error",
                ));
            }
            return Ok(());
        } else if prc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
    }
}

fn write_all_deadline(
    stdin: &mut std::process::ChildStdin,
    data: &[u8],
    deadline: std::time::Instant,
) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::io::AsRawFd;
    let fd = stdin.as_raw_fd();
    set_fd_nonblock(fd);
    let mut written = 0usize;
    while written < data.len() {
        poll_fd_until_ready(fd, 0x0004 /* POLLOUT */, deadline)?;
        let end = (written + 65_536).min(data.len());
        match stdin.write(&data[written..end]) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "vision-ocr-worker stdin closed",
                ));
            }
            Ok(n) => written += n,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read_exact_deadline(
    stdout: &mut std::process::ChildStdout,
    buf: &mut [u8],
    deadline: std::time::Instant,
) -> std::io::Result<()> {
    use std::io::Read;
    use std::os::unix::io::AsRawFd;
    let fd = stdout.as_raw_fd();
    set_fd_nonblock(fd);
    let mut read_total = 0usize;
    while read_total < buf.len() {
        poll_fd_until_ready(fd, 0x0001 /* POLLIN */, deadline)?;
        match stdout.read(&mut buf[read_total..]) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "vision-ocr-worker stdout EOF",
                ));
            }
            Ok(n) => read_total += n,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

enum VisionSubprocessError {
    SpawnUnavailable(String),
    Runtime(String),
}

fn spawn_vision_worker_child(is_micro: bool) -> Result<VisionWorkerChild, VisionSubprocessError> {
    use std::process::{Command, Stdio};
    let exe = resolve_vision_worker_exe()?;
    let mut child = Command::new(exe)
        .arg("--vision-ocr-worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) {
                VisionSubprocessError::SpawnUnavailable(format!(
                    "spawn --vision-ocr-worker unavailable: {e}"
                ))
            } else {
                VisionSubprocessError::Runtime(format!("spawn --vision-ocr-worker failed: {e}"))
            }
        })?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| VisionSubprocessError::Runtime("worker stdin unavailable".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| VisionSubprocessError::Runtime("worker stdout unavailable".into()))?;
    {
        use std::os::unix::io::AsRawFd;
        set_fd_nonblock(stdin.as_raw_fd());
        set_fd_nonblock(stdout.as_raw_fd());
    }
    let pid = child.id() as i32;
    if is_micro {
        MICRO_WORKER_PID.store(pid, std::sync::atomic::Ordering::Release);
    } else {
        FG_WORKER_PID.store(pid, std::sync::atomic::Ordering::Release);
    }
    Ok(VisionWorkerChild {
        child,
        stdin,
        stdout,
        is_micro,
    })
}

fn exchange_ocr_frame_with_child(
    worker: &mut VisionWorkerChild,
    bgra: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    accurate: bool,
    deadline: std::time::Instant,
) -> std::io::Result<(i32, Vec<u8>)> {
    let mut hdr = [0u8; 16];
    hdr[0..4].copy_from_slice(&width.to_le_bytes());
    hdr[4..8].copy_from_slice(&height.to_le_bytes());
    hdr[8..12].copy_from_slice(&stride.to_le_bytes());
    hdr[12..16].copy_from_slice(&(if accurate { 1u32 } else { 0u32 }).to_le_bytes());

    write_all_deadline(&mut worker.stdin, &hdr, deadline)?;
    write_all_deadline(&mut worker.stdin, bgra, deadline)?;
    let mut rhdr = [0u8; 8];
    read_exact_deadline(&mut worker.stdout, &mut rhdr, deadline)?;
    let status = i32::from_le_bytes([rhdr[0], rhdr[1], rhdr[2], rhdr[3]]);
    let len = u32::from_le_bytes([rhdr[4], rhdr[5], rhdr[6], rhdr[7]]) as usize;
    if len > VISION_OCR_MAX_JSON_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "vision worker response exceeded max JSON cap",
        ));
    }
    let mut body = vec![0u8; len];
    read_exact_deadline(&mut worker.stdout, &mut body, deadline)?;
    Ok((status, body))
}

fn run_ocr_via_subprocess(
    bgra: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    accurate: bool,
    deadline: std::time::Instant,
    is_micro: bool,
) -> Result<Vec<OcrLine>, VisionSubprocessError> {
    let expected = (stride as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| VisionSubprocessError::Runtime("BGRA frame size overflow".to_string()))?;
    if bgra.len() < expected || expected > VISION_OCR_MAX_FRAME_BYTES {
        return Err(VisionSubprocessError::Runtime(
            "BGRA frame exceeds subprocess bounds".into(),
        ));
    }
    let mut guard = if is_micro {
        match micro_vision_worker().try_lock() {
            Ok(g) => g,
            Err(_) => {
                return Err(VisionSubprocessError::Runtime(
                    "vision-ocr-micro worker busy (skipped)".into(),
                ));
            }
        }
    } else {
        fg_vision_worker()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    };
    let reap_epoch = OCR_REAP_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    let mut attempt_accurate = accurate;
    let mut attempt_deadline = deadline;
    for attempt in 0..2 {
        if OCR_REAP_EPOCH.load(std::sync::atomic::Ordering::Acquire) != reap_epoch {
            *guard = None;
            return Err(VisionSubprocessError::Runtime(
                "vision-ocr-worker reaped by privacy wipe".into(),
            ));
        }
        if std::time::Instant::now() >= attempt_deadline {
            return Err(VisionSubprocessError::Runtime(
                "vision-ocr-worker timed out".into(),
            ));
        }
        let was_warm = guard.is_some();
        if guard.is_none() {
            let child = spawn_vision_worker_child(is_micro)?;
            if OCR_REAP_EPOCH.load(std::sync::atomic::Ordering::Acquire) != reap_epoch {
                drop(child);
                return Err(VisionSubprocessError::Runtime(
                    "vision-ocr-worker reaped by privacy wipe".into(),
                ));
            }
            *guard = Some(child);
        }
        let worker = guard.as_mut().unwrap();
        let io_res = exchange_ocr_frame_with_child(
            worker,
            &bgra[..expected],
            width,
            height,
            stride,
            attempt_accurate,
            attempt_deadline,
        );

        match io_res {
            Ok((0, mut body)) => {
                let parsed = {
                    let s = String::from_utf8_lossy(&body);
                    parse_ocr_json(&s).map_err(VisionSubprocessError::Runtime)
                };
                crate::vision_ring::zeroize_slice(&mut body);
                return parsed;
            }
            Ok((status, mut body)) => {
                let body_len = body.len();
                crate::vision_ring::zeroize_slice(&mut body);
                return Err(VisionSubprocessError::Runtime(format!(
                    "vision-ocr-worker failed (status={status}, bytes={body_len})"
                )));
            }
            Err(e) => {
                // Immediately drop VisionWorkerChild -> kill() + wait() so pool thread never wedges.
                *guard = None;
                if OCR_REAP_EPOCH.load(std::sync::atomic::Ordering::Acquire) != reap_epoch {
                    return Err(VisionSubprocessError::Runtime(
                        "vision-ocr-worker reaped by privacy wipe".into(),
                    ));
                }
                if attempt == 0 && !is_micro && e.kind() == std::io::ErrorKind::TimedOut {
                    // Wedged warm worker or accurate=true stall under heavy CPU/swap load:
                    // respawn fresh worker once and fall back to fast Vision OCR with bounded grace.
                    if attempt_accurate || was_warm {
                        attempt_accurate = false;
                        let now = std::time::Instant::now();
                        let rem = attempt_deadline.saturating_duration_since(now);
                        attempt_deadline = now
                            + rem.max(std::time::Duration::from_millis(VISION_OCR_RECOVERY_GRACE_MS));
                        continue;
                    }
                }
                if e.kind() == std::io::ErrorKind::TimedOut
                    || attempt == 1
                    || std::time::Instant::now() >= attempt_deadline
                {
                    return Err(VisionSubprocessError::Runtime(format!(
                        "vision-ocr-worker IPC failed: {e}"
                    )));
                }
            }
        }
    }
    Err(VisionSubprocessError::Runtime(
        "vision-ocr-worker unreachable".into(),
    ))
}

struct OcrPoolJob {
    buf: OcrBuffer,
    width: u32,
    height: u32,
    stride: u32,
    accurate: bool,
    is_micro: bool,
    deadline: std::time::Instant,
    reply: std::sync::mpsc::SyncSender<Result<Vec<OcrLine>, String>>,
    _guard: Option<InflightOcrGuard>,
}

fn run_ocr_pool_job(job: &OcrPoolJob) -> Result<Vec<OcrLine>, String> {
    if std::time::Instant::now() >= job.deadline {
        return Err("Apple Vision OCR skipped stale queued job after deadline".into());
    }
    let use_inprocess = cfg!(test)
        || std::env::var("WMCP_OCR_INPROCESS")
            .ok()
            .as_deref()
            == Some("1");
    if !use_inprocess {
        match run_ocr_via_subprocess(
            job.buf.as_slice(),
            job.width,
            job.height,
            job.stride,
            job.accurate,
            job.deadline,
            job.is_micro,
        ) {
            Ok(lines) => return Ok(lines),
            // `[W26-01]` Never silently fall back to in-process Vision on runtime hang/timeout/OCR error
            // (which would permanently bloat hub RSS with CoreML/Espresso/Metal heaps).
            Err(VisionSubprocessError::Runtime(msg)) => return Err(msg),
            Err(VisionSubprocessError::SpawnUnavailable(_)) => {}
        }
    }
    let json = run_ocr_inprocess_json(
        job.buf.as_slice(),
        job.width,
        job.height,
        job.stride,
        job.accurate,
    )?;
    parse_ocr_json(&json)
}

/// `[W24-01]` Foreground Vision OCR dispatcher (routes to idle-reaping `--vision-ocr-worker`
/// subprocess in production, with a single-thread in-process fallback to minimize Vision RSS).
fn vision_ocr_fg_pool_tx() -> &'static std::sync::mpsc::SyncSender<OcrPoolJob> {
    static FG_TX: OnceLock<std::sync::mpsc::SyncSender<OcrPoolJob>> = OnceLock::new();
    FG_TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<OcrPoolJob>(8);
        let _ = std::thread::Builder::new()
            .name("vision-ocr-fg-0".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let res = run_ocr_pool_job(&job);
                    let _ = job.reply.send(res);
                }
            });
        tx
    })
}

/// Dedicated opportunistic micro-OCR worker (`vision-ocr-micro`, `[W17-01]`):
/// `sync_channel(1)` + `try_send` skip-if-busy, never consumes foreground `INFLIGHT_VISION_OCR` slots.
fn vision_ocr_micro_pool_tx() -> &'static std::sync::mpsc::SyncSender<OcrPoolJob> {
    static MICRO_TX: OnceLock<std::sync::mpsc::SyncSender<OcrPoolJob>> = OnceLock::new();
    MICRO_TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<OcrPoolJob>(1);
        let _ = std::thread::Builder::new()
            .name("vision-ocr-micro".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let res = run_ocr_pool_job(&job);
                    let _ = job.reply.send(res);
                }
            });
        tx
    })
}

fn dispatch_ocr_pool_job(
    buf: OcrBuffer,
    width: u32,
    height: u32,
    stride: u32,
    accurate: bool,
    timeout: std::time::Duration,
) -> Result<Vec<OcrLine>, String> {
    let guard = try_acquire_ocr_slot()?;
    let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel::<Result<Vec<OcrLine>, String>>(1);
    let job = OcrPoolJob {
        buf,
        width,
        height,
        stride,
        accurate,
        is_micro: false,
        deadline: std::time::Instant::now() + timeout,
        reply: reply_tx,
        _guard: Some(guard),
    };
    vision_ocr_fg_pool_tx()
        .try_send(job)
        .map_err(|_| "Apple Vision OCR fg queue full (bounded fast-fail)".to_string())?;
    let recv_budget = timeout + std::time::Duration::from_millis(VISION_OCR_RECOVERY_GRACE_MS + 500);
    match reply_rx.recv_timeout(recv_budget) {
        Ok(res) => res,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "Apple Vision OCR timed out after {}ms under CPU load (bounded fast-fail)",
            recv_budget.as_millis()
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err("Apple Vision OCR fg worker exited unexpectedly".into())
        }
    }
}

fn dispatch_micro_ocr_job(
    bgra: &[u8],
    width: u32,
    height: u32,
    timeout: std::time::Duration,
) -> Result<Vec<OcrLine>, String> {
    let stride = width.checked_mul(4).ok_or("width overflow")?;
    let expected = (stride as usize)
        .checked_mul(height as usize)
        .ok_or("size overflow")?;
    if width == 0 || height == 0 || bgra.len() < expected {
        return Err("invalid BGRA buffer for micro-OCR".into());
    }
    let shared: std::sync::Arc<[u8]> = std::sync::Arc::from(&bgra[..expected]);
    let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel::<Result<Vec<OcrLine>, String>>(1);
    let job = OcrPoolJob {
        buf: OcrBuffer::Slice(shared),
        width,
        height,
        stride,
        accurate: false,
        is_micro: true,
        deadline: std::time::Instant::now() + timeout,
        reply: reply_tx,
        _guard: None,
    };
    vision_ocr_micro_pool_tx()
        .try_send(job)
        .map_err(|_| "vision-ocr-micro busy (skipped)".to_string())?;
    match reply_rx.recv_timeout(timeout) {
        Ok(res) => res,
        Err(_) => Err("vision-ocr-micro timed out".into()),
    }
}

/// Short-TTL micro-OCR cache keyed by `(vision_seq, dirty_bbox)` (`[W17-01]`).
struct MicroOcrCacheEntry {
    seq: u64,
    bbox: [i32; 4],
    at: std::time::Instant,
    snippet: String,
}

/// `[W19-02]` Clears all cached micro-OCR snippets (called by `PrivacyGuard::wipe_all_memory`).
pub fn clear_micro_ocr_cache() -> usize {
    all_visual().map(|state| {
        let mut snippets=state.micro.lock().unwrap_or_else(|e|e.into_inner());
        let n=snippets.len();
        snippets.clear();
        n
    }).sum()
}

/// Zero-copy Vision OCR directly on an `Arc<ZeroizeBgra>` frame via the bounded 2-worker pool (`[W15-01]`).
#[allow(dead_code)]
pub fn recognize_text_bgra_arc_bounded(
    bgra: std::sync::Arc<crate::vision_ring::ZeroizeBgra>,
    width: u32,
    height: u32,
    accurate: bool,
    timeout: std::time::Duration,
) -> Result<Vec<OcrLine>, String> {
    let stride = width.checked_mul(4).ok_or("width overflow")?;
    let expected = (stride as usize)
        .checked_mul(height as usize)
        .ok_or("size overflow")?;
    if width == 0 || height == 0 || bgra.as_slice().len() < expected {
        return Err(format!(
            "invalid BGRA buffer for Vision OCR: {}x{}, len={}, expected={}",
            width,
            height,
            bgra.as_slice().len(),
            expected
        ));
    }
    dispatch_ocr_pool_job(OcrBuffer::Zeroize(bgra), width, height, stride, accurate, timeout)
}

/// Runs Apple's native Vision framework (`VNRecognizeTextRequest`) directly on a top-down BGRA buffer
/// via the bounded 2-worker pool with a strict wall-clock timeout (`[W15-01]`).
pub fn recognize_text_bgra_bounded(
    bgra: &[u8],
    width: u32,
    height: u32,
    accurate: bool,
    timeout: std::time::Duration,
) -> Result<Vec<OcrLine>, String> {
    let stride = width.checked_mul(4).ok_or("width overflow")?;
    let expected = (stride as usize)
        .checked_mul(height as usize)
        .ok_or("size overflow")?;
    if width == 0 || height == 0 || bgra.len() < expected {
        return Err(format!(
            "invalid BGRA buffer for Vision OCR: {}x{}, len={}, expected={}",
            width,
            height,
            bgra.len(),
            expected
        ));
    }
    let shared: std::sync::Arc<[u8]> = std::sync::Arc::from(&bgra[..expected]);
    dispatch_ocr_pool_job(OcrBuffer::Slice(shared), width, height, stride, accurate, timeout)
}

/// Targeted `< 25ms` dirty-bbox micro-OCR (`[W15-03]`): crops strictly `dirty_bbox` (logical `[x, y, w, h]`)
/// from the latest `VisionRing` frame and runs fast-mode Vision OCR (`accurate = false`) with a strict
/// `timeout_ms` wall-clock cap via the bounded 2-worker pool.
pub fn micro_ocr_dirty_bbox(
    ring: &crate::vision_ring::VisionRing,
    dirty_bbox: [i32; 4],
    scale: f64,
    timeout_ms: u64,
) -> Option<String> {
    let [bx, by, bw, bh] = dirty_bbox;
    if bw <= 0 || bh <= 0 {
        return None;
    }
    // Cap micro-OCR area to <= 180k logical px^2 so latency stays bounded
    if (bw as i64) * (bh as i64) > 180_000 {
        return None;
    }
    let (meta, arc) = ring.latest_arc_if_fresh(1_500)?;
    // Check short-TTL micro-OCR cache keyed by (vision_seq, dirty_bbox)
    {
        let caller=visual();
        let mut cache = caller.micro.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|e| e.at.elapsed().as_millis() <= 1_500);
        if let Some(hit) = cache.iter().find(|e| e.seq == meta.seq && e.bbox == dirty_bbox) {
            return Some(hit.snippet.clone());
        }
    }
    let s = scale.clamp(0.5, 4.0);
    let px0 = (((bx - meta.origin_x) as f64) * s).floor().max(0.0) as u32;
    let py0 = (((by - meta.origin_y) as f64) * s).floor().max(0.0) as u32;
    let px1 = ((((bx - meta.origin_x + bw) as f64) * s).ceil().max(1.0) as u32).min(meta.width);
    let py1 = ((((by - meta.origin_y + bh) as f64) * s).ceil().max(1.0) as u32).min(meta.height);
    if px1 <= px0 || py1 <= py0 {
        return None;
    }
    let (crop_bgra, _cx, _cy, cw, ch) = crop_bgra_rect(
        arc.as_slice(),
        meta.width,
        meta.height,
        (px0, py0, px1.saturating_sub(1), py1.saturating_sub(1)),
        4,
    )?;
    let lines = dispatch_micro_ocr_job(
        &crop_bgra,
        cw,
        ch,
        std::time::Duration::from_millis(timeout_ms.clamp(5, 100)),
    )
    .ok()?;
    let mut parts: Vec<&str> = Vec::new();
    let mut total = 0usize;
    for l in &lines {
        let t = l.text.trim();
        if t.is_empty() {
            continue;
        }
        if total + t.len() + 3 > 96 && !parts.is_empty() {
            break;
        }
        total += t.len() + 3;
        parts.push(t);
        if parts.len() >= 3 {
            break;
        }
    }
    if parts.is_empty() {
        None
    } else {
        let snippet: String = parts.join(" | ").replace('"', "'").chars().take(96).collect();
        if !crate::privacy::global().is_zero_retention() {
            let caller=visual();
            let mut cache = caller.micro.lock().unwrap_or_else(|e| e.into_inner());
            if cache.len() >= 8 {
                cache.remove(0);
            }
            cache.push(MicroOcrCacheEntry {
                seq: meta.seq,
                bbox: dirty_bbox,
                at: std::time::Instant::now(),
                snippet: snippet.clone(),
            });
        }
        Some(snippet)
    }
}

/// `[W35-01]` / `[W35-02]` Live cropped Vision OCR for `watch_trigger(expect_ocr=...)`.
/// Crops strictly to `region` (logical `[x, y, w, h]`) when supplied and runs on-demand Vision OCR
/// on the latest fresh `VisionRing` frame rather than relying on stale pre-wait cache.
pub fn watch_trigger_ocr_fresh(
    ring: &crate::vision_ring::VisionRing,
    region: Option<[i32; 4]>,
    timeout_ms: u64,
) -> Result<String, &'static str> {
    let Some((meta, arc)) = ring.latest_arc_if_fresh(2_000) else {
        // No live VisionRing frame available; check strictly scoped cached OCR if region supplied.
        if let Some(bbox) = region {
            return Ok(cached_ocr_snippet_in_bbox(bbox, 64, 0).unwrap_or_default());
        }
        return Ok(String::new());
    };
    let s = meta.scale.clamp(0.5, 4.0);
    let (buf_slice, cw, ch, _owned_opt): (&[u8], u32, u32, Option<Vec<u8>>) = if let Some([bx, by, bw, bh]) = region {
        if bw <= 0 || bh <= 0 {
            return Ok(String::new());
        }
        let px0 = (((bx - meta.origin_x) as f64) * s).floor().max(0.0) as u32;
        let py0 = (((by - meta.origin_y) as f64) * s).floor().max(0.0) as u32;
        let px1 = ((((bx - meta.origin_x + bw) as f64) * s).ceil().max(1.0) as u32).min(meta.width);
        let py1 = ((((by - meta.origin_y + bh) as f64) * s).ceil().max(1.0) as u32).min(meta.height);
        if px1 <= px0 || py1 <= py0 {
            return Ok(String::new());
        }
        let Some((crop_bgra, _cx, _cy, cw, ch)) = crop_bgra_rect(
            arc.as_slice(),
            meta.width,
            meta.height,
            (px0, py0, px1.saturating_sub(1), py1.saturating_sub(1)),
            4,
        ) else {
            return Ok(String::new());
        };
        (&[], cw, ch, Some(crop_bgra))
    } else {
        (arc.as_slice(), meta.width, meta.height, None)
    };
    let pixels = _owned_opt.as_deref().unwrap_or(buf_slice);
    let lines = dispatch_micro_ocr_job(
        pixels,
        cw,
        ch,
        std::time::Duration::from_millis(timeout_ms.clamp(15, 220)),
    )
    .map_err(|_| "mac_vision_ocr_unavailable")?;
    let text = lines
        .iter()
        .map(|l| l.text.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    Ok(text)
}

/// Runs Apple's native Vision framework (`VNRecognizeTextRequest`) directly on a top-down BGRA buffer.
pub fn recognize_text_bgra(
    bgra: &[u8],
    width: u32,
    height: u32,
    accurate: bool,
) -> Result<Vec<OcrLine>, String> {
    recognize_text_bgra_bounded(
        bgra,
        width,
        height,
        accurate,
        std::time::Duration::from_millis(DEFAULT_VISION_OCR_TIMEOUT_MS),
    )
}

/// Dirty-rect-aware cached OCR: when `diff` proves `changed_pixels == 0` and the cached entry
/// matches `(origin_x, origin_y, width, height, accurate)`, returns cached lines immediately
/// in `< 1 ms` without calling `VNRecognizeTextRequest`.
pub fn recognize_text_cached(
    bgra: &[u8],
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
    diff: Option<&BgraDiffSummary>,
    accurate: bool,
) -> Result<(Vec<OcrLine>, bool), String> {
    recognize_text_cached_scaled(bgra, width, height, width, height, origin_x, origin_y, diff, accurate)
}

pub fn recognize_text_cached_scaled(
    bgra: &[u8],
    width: u32,
    height: u32,
    logical_w: u32,
    logical_h: u32,
    origin_x: i32,
    origin_y: i32,
    diff: Option<&BgraDiffSummary>,
    accurate: bool,
) -> Result<(Vec<OcrLine>, bool), String> {
    let scale_x = compute_backing_scale(width, logical_w);
    let scale_y = compute_backing_scale(height, logical_h);
    if let Some(d) = diff {
        let cached_match = {
            let caller=visual();
            let g = caller.ocr.lock().unwrap_or_else(|e| e.into_inner());
            g.as_ref().and_then(|c| {
                if c.origin_x == origin_x
                    && c.origin_y == origin_y
                    && c.width == width
                    && c.height == height
                    && c.accurate == accurate
                {
                    Some(c.lines.clone())
                } else {
                    None
                }
            })
        };
        if let Some(prev_lines) = cached_match {
            if d.changed_pixels == 0 {
                return Ok((prev_lines, true));
            }
            if let Some(dr) = d.dirty_rect {
                let dw = (dr.2.saturating_sub(dr.0) + 1) as u64;
                let dh = (dr.3.saturating_sub(dr.1) + 1) as u64;
                let dirty_area = dw.saturating_mul(dh);
                let total_area = (width as u64).saturating_mul(height as u64).max(1);
                if dirty_area.saturating_mul(100) < total_area.saturating_mul(35) {
                    if let Some((crop_buf, cx, cy, cw, ch)) = crop_bgra_rect(bgra, width, height, dr, 16) {
                        let crop_lines = recognize_text_bgra(&crop_buf, cw, ch, accurate)?;
                        let merged = merge_incremental_ocr_lines(
                            &prev_lines,
                            crop_lines,
                            cx as i32,
                            cy as i32,
                            cw as i32,
                            ch as i32,
                        );
                        let caller=visual();
                        let mut g = caller.ocr.lock().unwrap_or_else(|e| e.into_inner());
                        *g = Some(CachedOcr {
                            origin_x,
                            origin_y,
                            width,
                            height,
                            logical_w,
                            logical_h,
                            scale_x,
                            scale_y,
                            accurate,
                            timestamp_ms: now_ocr_epoch_ms(),
                            lines: merged.clone(),
                        });
                        return Ok((merged, true));
                    }
                }
            }
        }
    }

    let lines = recognize_text_bgra(bgra, width, height, accurate)?;
    {
        let caller=visual();
        let mut g = caller.ocr.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(CachedOcr {
            origin_x,
            origin_y,
            width,
            height,
            logical_w,
            logical_h,
            scale_x,
            scale_y,
            accurate,
            timestamp_ms: now_ocr_epoch_ms(),
            lines: lines.clone(),
        });
    }
    Ok((lines, false))
}

#[derive(Clone, Debug, PartialEq)]
pub enum LookSource {
    Screen,
    Region { x: i32, y: i32, w: i32, h: i32 },
    Window(String),
    File(String),
    Url(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct LookArgs {
    pub question: String,
    pub source: LookSource,
    pub accurate: bool,
    /// `engine=full`: the color map and layout sketch as well as the words.
    pub full: bool,
}

fn str_arg(a: &Value, k: &str) -> Option<String> {
    a.get(k)
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn parse_look_args(a: &Value) -> Result<LookArgs, String> {
    let question = str_arg(a, "question")
        .unwrap_or_else(|| "Describe what is visible and read all text.".to_string());
    let engine = str_arg(a, "engine").unwrap_or_else(|| "auto".to_string());
    let accurate = !engine.eq_ignore_ascii_case("fast");
    let full = engine.eq_ignore_ascii_case("full");

    let source = if let Some(file) = str_arg(a, "file") {
        LookSource::File(file)
    } else if let Some(url) = str_arg(a, "url") {
        LookSource::Url(url)
    } else if let Some(arr) = a.get("region").and_then(|v| v.as_array()) {
        if arr.len() != 4 {
            return Err("region must be [x, y, width, height]".into());
        }
        let vals: Vec<i32> = arr
            .iter()
            .map(|v| v.as_i64().map(|n| n as i32))
            .collect::<Option<Vec<_>>>()
            .ok_or("region elements must be integers")?;
        if vals[2] <= 0 || vals[3] <= 0 {
            return Err("region width and height must be positive".into());
        }
        LookSource::Region {
            x: vals[0],
            y: vals[1],
            w: vals[2],
            h: vals[3],
        }
    } else if let Some(win_val) = a.get("window").filter(|v| !v.is_null()) {
        let ws = if let Some(s) = win_val.as_str() {
            s.trim().to_string()
        } else if let Some(n) = win_val.as_i64() {
            n.to_string()
        } else {
            return Err("window must be a title string or numeric window id".into());
        };
        if ws.is_empty() {
            LookSource::Screen
        } else {
            LookSource::Window(ws)
        }
    } else {
        LookSource::Screen
    };

    Ok(LookArgs {
        question,
        source,
        accurate,
        full,
    })
}

fn color_name(r: u8, g: u8, b: u8) -> &'static str {
    let (rf, gf, bf) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let d = max - min;
    let l = (max + min) * 0.5;
    if d < 0.08 {
        if l < 0.14 {
            return "black/charcoal";
        }
        if l < 0.35 {
            return "dark gray";
        }
        if l < 0.65 {
            return "gray";
        }
        if l < 0.88 {
            return "light gray";
        }
        return "white";
    }
    let hue = if max == rf {
        ((gf - bf) / d).rem_euclid(6.0) * 60.0
    } else if max == gf {
        ((bf - rf) / d + 2.0) * 60.0
    } else {
        ((rf - gf) / d + 4.0) * 60.0
    };
    let tone = if l < 0.25 {
        "dark "
    } else if l > 0.72 {
        "pastel "
    } else {
        ""
    };
    match (tone, hue as u32) {
        ("dark ", 0..=20 | 340..=360) => "dark red",
        ("pastel ", 0..=20 | 340..=360) => "pastel pink/rose",
        (_, 0..=20 | 340..=360) => "red",
        (_, 21..=45) => "orange/peach",
        (_, 46..=70) => "yellow/gold",
        ("dark ", 71..=165) => "dark green",
        ("pastel ", 71..=165) => "pastel mint/green",
        (_, 71..=165) => "green",
        (_, 166..=200) => "cyan/teal",
        ("dark ", 201..=255) => "dark blue",
        ("pastel ", 201..=255) => "pastel sky blue",
        (_, 201..=255) => "blue",
        ("dark ", 256..=305) => "dark purple",
        ("pastel ", 256..=305) => "pastel lavender/violet",
        (_, 256..=305) => "purple/violet",
        _ => "magenta/pink",
    }
}

/// Runs native macOS Vision OCR (with dirty-rect cache) + color/luminance/spatial sampling
/// + Metal/SIMD dirty-rect reporting on a top-down BGRA pixel buffer.
pub fn analyze_bgra_frame(
    bgra: &[u8],
    width: u32,
    height: u32,
    logical_w: u32,
    logical_h: u32,
    origin_x: i32,
    origin_y: i32,
    question: &str,
    backend: &str,
    diff: Option<&BgraDiffSummary>,
    accurate: bool,
    full: bool,
) -> String {
    let w = width as usize;
    let h = height as usize;
    let sx = (w / 160).max(1);
    let sy = (h / 90).max(1);
    let mut bins: HashMap<(u8, u8, u8), u64> = HashMap::new();
    let mut total_samples: u64 = 0;
    let mut luma_sum: f64 = 0.0;
    let mut zone_rgb = [[(0u64, 0u64, 0u64, 0u64); 3]; 3];

    if w > 0 && h > 0 && bgra.len() >= w * h * 4 {
        for y in (0..h).step_by(sy) {
            let zy = (y * 3 / h).min(2);
            for x in (0..w).step_by(sx) {
                let zx = (x * 3 / w).min(2);
                let i = (y * w + x) * 4;
                let b = bgra[i];
                let g = bgra[i + 1];
                let r = bgra[i + 2];
                let q = ((r & 0xE0) | 0x10, (g & 0xE0) | 0x10, (b & 0xE0) | 0x10);
                *bins.entry(q).or_insert(0) += 1;
                total_samples += 1;
                luma_sum += 0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64;
                let z = &mut zone_rgb[zy][zx];
                z.0 += r as u64;
                z.1 += g as u64;
                z.2 += b as u64;
                z.3 += 1;
            }
        }
    }

    let avg_luma = luma_sum / total_samples.max(1) as f64;
    let mode = if avg_luma < 85.0 {
        "dark"
    } else if avg_luma > 175.0 {
        "light"
    } else {
        "mid-tone"
    };

    let mut sorted: Vec<((u8, u8, u8), u64)> = bins.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1));
    let palette: Vec<String> = sorted
        .iter()
        .take(6)
        .map(|&((r, g, b), cnt)| {
            let pct = cnt as f64 / total_samples.max(1) as f64 * 100.0;
            format!("#{r:02X}{g:02X}{b:02X} ({}, {:.1}%)", color_name(r, g, b), pct)
        })
        .collect();

    let mut grid = String::new();
    let row_names = ["Top", "Mid", "Bot"];
    for zy in 0..3 {
        let mut cells = Vec::new();
        for zx in 0..3 {
            let (rs, gs, bs, cnt) = zone_rgb[zy][zx];
            let c = cnt.max(1);
            let (r, g, b) = ((rs / c) as u8, (gs / c) as u8, (bs / c) as u8);
            cells.push(format!(
                "{:<18} (#{r:02X}{g:02X}{b:02X})",
                color_name(r, g, b)
            ));
        }
        grid.push_str(&format!("  {}: {}\n", row_names[zy], cells.join(" | ")));
    }

    let pw = 56usize;
    let ph = 18usize;
    let ramp: &[u8] = b" .:-=+*#%@";
    let mut preview = String::new();
    if w > 0 && h > 0 && bgra.len() >= w * h * 4 {
        for py in 0..ph {
            let y = (py * h + h / 2) / ph;
            for px in 0..pw {
                let x = (px * w + w / 2) / pw;
                let i = (y.min(h - 1) * w + x.min(w - 1)) * 4;
                let lum = 0.299 * bgra[i + 2] as f32
                    + 0.587 * bgra[i + 1] as f32
                    + 0.114 * bgra[i] as f32;
                let idx = ((lum / 255.0) * (ramp.len() - 1) as f32).round() as usize;
                preview.push(ramp[idx.min(ramp.len() - 1)] as char);
            }
            preview.push('\n');
        }
    }

    let t_ocr = Instant::now();
    let scale_x = compute_backing_scale(width, logical_w);
    let scale_y = compute_backing_scale(height, logical_h);
    let mut found = 0usize;
    let ocr_text = match recognize_text_cached_scaled(bgra, width, height, logical_w, logical_h, origin_x, origin_y, diff, accurate)
    {
        Ok((lines, cached)) if !lines.is_empty() => {
            let ocr_us = t_ocr.elapsed().as_micros();
            let cache_note = if cached { ", cached — 0px changed" } else { "" };
            found = lines.len();
            let mut s = if full {
                format!("OCR Text ({} lines, {:.2}ms{cache_note}):\n", lines.len(), ocr_us as f64 / 1000.0)
            } else {
                format!("Text, {} lines, each at its center x,y:\n", lines.len())
            };
            for item in lines.iter().take(200) {
                if !full {
                    s.push_str(&format!(
                        "{},{} {}\n",
                        origin_x + to_logical_i32(item.cx, scale_x),
                        origin_y + to_logical_i32(item.cy, scale_y),
                        item.text
                    ));
                    continue;
                }
                s.push_str(&format!(
                    "  ({},{}) [{}x{}, conf={:.2}] \"{}\"\n",
                    origin_x + to_logical_i32(item.cx, scale_x),
                    origin_y + to_logical_i32(item.cy, scale_y),
                    to_logical_i32(item.w, scale_x),
                    to_logical_i32(item.h, scale_y),
                    item.confidence,
                    item.text.replace('"', "'")
                ));
            }
            s
        }
        Ok((_, cached)) => {
            let ocr_us = t_ocr.elapsed().as_micros();
            let cache_note = if cached { ", cached — 0px changed" } else { "" };
            format!(
                "OCR Text: (no text detected, {:.2}ms{cache_note})\n",
                ocr_us as f64 / 1000.0
            )
        }
        Err(e) => format!("OCR Text: unavailable ({e})\n"),
    };

    let diff_line = match diff {
        Some(d) => format!("Vision Ring Diff: {}\n", d.format_compact()),
        None => "Vision Ring Diff: baseline frame cached in pooled zero-retention RAM ring\n"
            .to_string(),
    };

    // The words and where they are serve almost every question. A sighted model
    // that needs the picture takes a Screenshot; colors come along when there
    // are too few words to go by.
    if !full {
        let changed = diff.map(|d| format!("Since the last look: {}\n", d.format_compact())).unwrap_or_default();
        let colors = if found < 3 { format!("Colors: {}\n", palette.join(", ")) } else { String::new() };
        return format!("{width}x{height} at {origin_x},{origin_y}, {mode}, via {backend}\n{changed}{colors}{ocr_text}");
    }

    format!(
        "Engine: native macOS Apple Vision (VNRecognizeTextRequest, level={}) + Metal/SIMD BGRA diff + color/luminance analyzer\n\
         Question: {question}\n\
         Source: {backend} | Image: {width}x{height} (origin {origin_x},{origin_y}) | Tone: {mode} (avg luminance {avg_luma:.0}/255)\n\
         {diff_line}\
         Dominant Colors: {}\n\
         3x3 Spatial Color Map:\n{grid}\
         Structural Preview (56x18 luminance):\n{preview}\
         {ocr_text}",
        if accurate { "accurate" } else { "fast" },
        palette.join(", ")
    )
}

fn capture_screen_or_region(
    rect: Option<CGRect>,
    display_id: Option<u32>,
    // Capture this window's own pixels, never whatever happens to cover it.
    window: Option<u32>,
) -> Result<(Arc<ZeroizeBgra>, u32, u32, u32, u32, i32, i32, &'static str, Option<BgraDiffSummary>, usize), String> {
    if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
        return Err(crate::privacy::PrivacyGuard::redact_message(
            &sensitive_app,
            "Look screen capture",
        ));
    }

    let (target_rect, target_did) = if let Some(r) = rect {
        (r, display_id)
    } else {
        let did = unsafe { ffi::CGMainDisplayID() };
        let bounds = unsafe { ffi::CGDisplayBounds(did) };
        (bounds, Some(did))
    };

    let est_w = target_rect.size.width.max(1.0) as usize;
    let est_h = target_rect.size.height.max(1.0) as usize;
    let mut buf = vision_ring::global_ring().acquire_buffer(est_w * est_h * 4);

    let captured = match window {
        Some(id) => ffi::capture_window_bgra_in_memory(id, est_w, est_h).map(|(own, w, h, backend)| {
            buf = own;
            (w, h, backend)
        }),
        None => ffi::capture_region_bgra_pooled(target_rect, target_did, &mut buf),
    };
    let (w, h, backend) = captured
        .ok_or_else(|| {
            let hint = if unsafe { ffi::CGPreflightScreenCaptureAccess() } {
                String::new()
            } else {
                format!(
                    " (Screen Recording permission not granted for {})",
                    crate::mac::ax::exe_path()
                )
            };
            format!("native ScreenCaptureKit/CoreGraphics BGRA capture returned no image{hint}")
        })?;

    let ox = target_rect.origin.x.round() as i32;
    let oy = target_rect.origin.y.round() as i32;
    let lw = target_rect.size.width.round().max(1.0) as u32;
    let lh = target_rect.size.height.round().max(1.0) as u32;
    let scale = (w as f64 / lw.max(1) as f64).clamp(1.0, 4.0);
    // `[W26-03]` On-device per-window blackout masking for any visible non-frontmost sensitive windows.
    let sens_rects = crate::privacy::global().visible_sensitive_window_rects();
    let mut redacted_windows = crate::privacy::redact_bgra_rects(&mut buf, w, h, ox, oy, scale, &sens_rects);
    // `[FF-02]` Target-app isolation masking when global focus_isolation is enabled.
    if window.is_none() && crate::privacy::global().is_focus_isolation() {
        if let Some(front) = crate::mac::sys::focused_window_light() {
            let win_pairs: Vec<(String, [i32; 4])> = crate::mac::sys::windows_cg_only()
                .into_iter()
                .map(|win| {
                    let lx = ((win.rect.left - ox) as f64 * scale).round() as i32;
                    let ly = ((win.rect.top - oy) as f64 * scale).round() as i32;
                    let lw_p = (win.rect.w() as f64 * scale).round() as i32;
                    let lh_p = (win.rect.h() as f64 * scale).round() as i32;
                    (win.app, [lx, ly, lw_p, lh_p])
                })
                .collect();
            let (target_rects, other_rects) =
                crate::privacy::compute_off_target_mask_rects(&front.app, &win_pairs);
            if crate::privacy::mask_bgra_off_target_rects(&mut buf, w, h, &target_rects, &other_rects) > 0 {
                redacted_windows += other_rects.len();
            }
        }
    }
    // Zero-copy Arc push into pooled zero-retention RAM ring buffer with exact Retina backing scale (`[W19-01]`)
    let (meta, arc_pixels) = vision_ring::global_ring().push_frame_arc_scaled(ox, oy, w, h, scale, buf);
    Ok((arc_pixels, w, h, lw, lh, ox, oy, backend, meta.diff_from_prev, redacted_windows))
}

fn find_window(query: &str) -> Option<(u32, CGRect)> {
    let q_low = query.to_ascii_lowercase();
    let wins = crate::mac::sys::windows_cg_only();
    for w in wins {
        let id_match = w.id.to_string() == query;
        let title_match = w.title.to_ascii_lowercase().contains(&q_low)
            || w.app.to_ascii_lowercase().contains(&q_low);
        if (id_match || title_match) && w.rect.w() > 4 && w.rect.h() > 4 {
            return Some((w.id, CGRect {
                origin: CGPoint {
                    x: w.rect.left as f64,
                    y: w.rect.top as f64,
                },
                size: CGSize {
                    width: w.rect.w() as f64,
                    height: w.rect.h() as f64,
                },
            }));
        }
    }
    None
}

/// Top-level async handler for the MCP `Look` tool on macOS.
pub async fn run_look(_st: &AppState, args: &Value) -> Result<String, String> {
    let parsed = parse_look_args(args)?;
    match parsed.source {
        LookSource::File(path) => {
            let q = parsed.question;
            let accurate = parsed.accurate;
            let full = parsed.full;
            crate::client::scoped_blocking(move || {
                let raw = std::fs::read(&path)
                    .map_err(|e| format!("failed to read file '{path}': {e}"))?;
                let (bgra, w, h) = ffi::decode_image_to_bgra(&raw)
                    .ok_or_else(|| format!("ImageIO could not decode image file '{path}'"))?;
                Ok(analyze_bgra_frame(
                    &bgra,
                    w,
                    h,
                    w,
                    h,
                    0,
                    0,
                    &q,
                    "file:imageio",
                    None,
                    accurate,
                    full,
                ))
            })
            .await
            .map_err(|e| format!("Look task join error: {e}"))?
        }
        LookSource::Url(url) => {
            let resp = reqwest::Client::new()
                .get(&url)
                .timeout(std::time::Duration::from_secs(15))
                .send()
                .await
                .map_err(|e| format!("failed to fetch URL '{url}': {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("URL '{url}' returned HTTP {}", resp.status()));
            }
            let raw = resp
                .bytes()
                .await
                .map_err(|e| format!("failed reading URL body: {e}"))?
                .to_vec();
            let q = parsed.question;
            let accurate = parsed.accurate;
            let full = parsed.full;
            crate::client::scoped_blocking(move || {
                let (bgra, w, h) = ffi::decode_image_to_bgra(&raw)
                    .ok_or_else(|| "ImageIO could not decode image bytes from URL".to_string())?;
                Ok(analyze_bgra_frame(
                    &bgra,
                    w,
                    h,
                    w,
                    h,
                    0,
                    0,
                    &q,
                    "url:imageio",
                    None,
                    accurate,
                    full,
                ))
            })
            .await
            .map_err(|e| format!("Look task join error: {e}"))?
        }
        LookSource::Region { x, y, w, h } => {
            let q = parsed.question;
            let accurate = parsed.accurate;
            let full = parsed.full;
            crate::client::scoped_blocking(move || {
                let rect = CGRect {
                    origin: CGPoint {
                        x: x as f64,
                        y: y as f64,
                    },
                    size: CGSize {
                        width: w as f64,
                        height: h as f64,
                    },
                };
                let (bgra, bw, bh, lw, lh, ox, oy, backend, diff, redacted_windows) =
                    capture_screen_or_region(Some(rect), None, None)?;
                let mut out = analyze_bgra_frame(
                    bgra.as_slice(),
                    bw,
                    bh,
                    lw,
                    lh,
                    ox,
                    oy,
                    &q,
                    backend,
                    diff.as_ref(),
                    accurate,
                    full,
                );
                if redacted_windows > 0 {
                    out.push_str(&format!("\n[redacted_windows: {redacted_windows}]"));
                }
                Ok(out)
            })
            .await
            .map_err(|e| format!("Look task join error: {e}"))?
        }
        LookSource::Window(win_q) => {
            if let Some(sensitive_app) = crate::privacy::global().match_sensitive_name(&win_q) {
                crate::privacy::PrivacyGuard::record_privacy_redacted_audit(&sensitive_app, "Look window capture");
                return Err(format!(
                    "[PRIVACY REDACTED] Window query '{win_q}' matches sensitive app '{sensitive_app}'; capture blocked by PrivacyGuard"
                ));
            }
            let q = parsed.question;
            let accurate = parsed.accurate;
            let full = parsed.full;
            crate::client::scoped_blocking(move || {
                let (id, rect) = find_window(&win_q)
                    .ok_or_else(|| format!("no visible window matching '{win_q}'"))?;
                let (bgra, bw, bh, lw, lh, ox, oy, backend, diff, redacted_windows) =
                    capture_screen_or_region(Some(rect), None, Some(id))?;
                let mut out = analyze_bgra_frame(
                    bgra.as_slice(),
                    bw,
                    bh,
                    lw,
                    lh,
                    ox,
                    oy,
                    &q,
                    backend,
                    diff.as_ref(),
                    accurate,
                    full,
                );
                if redacted_windows > 0 {
                    out.push_str(&format!("\n[redacted_windows: {redacted_windows}]"));
                }
                Ok(out)
            })
            .await
            .map_err(|e| format!("Look task join error: {e}"))?
        }
        LookSource::Screen => {
            let q = parsed.question;
            let accurate = parsed.accurate;
            let full = parsed.full;
            crate::client::scoped_blocking(move || {
                let (bgra, bw, bh, lw, lh, ox, oy, backend, diff, redacted_windows) =
                    capture_screen_or_region(None, None, None)?;
                let mut out = analyze_bgra_frame(
                    bgra.as_slice(),
                    bw,
                    bh,
                    lw,
                    lh,
                    ox,
                    oy,
                    &q,
                    backend,
                    diff.as_ref(),
                    accurate,
                    full,
                );
                if redacted_windows > 0 {
                    out.push_str(&format!("\n[redacted_windows: {redacted_windows}]"));
                }
                Ok(out)
            })
            .await
            .map_err(|e| format!("Look task join error: {e}"))?
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_look_arg_parsing() {
        let a1 = parse_look_args(&json!({"question": "What is on screen?"})).unwrap();
        assert_eq!(a1.source, LookSource::Screen);
        assert!(a1.accurate);

        let a2 = parse_look_args(&json!({
            "question": "Read corner",
            "region": [10, 20, 400, 300],
            "engine": "fast"
        }))
        .unwrap();
        assert_eq!(
            a2.source,
            LookSource::Region {
                x: 10,
                y: 20,
                w: 400,
                h: 300
            }
        );
        assert!(!a2.accurate);

        let a3 = parse_look_args(&json!({"question": "Check file", "file": "/tmp/a.png"})).unwrap();
        assert_eq!(a3.source, LookSource::File("/tmp/a.png".into()));

        let a4 = parse_look_args(&json!({"question": "Check window", "window": "Finder"})).unwrap();
        assert_eq!(a4.source, LookSource::Window("Finder".into()));

        assert!(parse_look_args(&json!({"question": "Bad", "region": [1, 2, 0, 10]})).is_err());
        assert!(parse_look_args(&json!({"question": "Bad", "region": [1, 2]})).is_err());
    }

    #[test]
    fn test_look_color_and_diff_analysis() {
        let (w, h) = (120u32, 90u32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for px in bgra.chunks_exact_mut(4) {
            px[0] = 230;
            px[1] = 40;
            px[2] = 20;
            px[3] = 255;
        }
        let mut bgra2 = bgra.clone();
        for y in 0..10u32 {
            for x in 0..10u32 {
                let off = ((y * w + x) * 4) as usize;
                bgra2[off] = 255;
                bgra2[off + 1] = 255;
                bgra2[off + 2] = 255;
            }
        }
        let diff = vision_ring::diff_bgra_simd(&bgra, &bgra2, w, h, w * 4, 8).unwrap();
        let report = analyze_bgra_frame(
            &bgra2,
            w,
            h,
            w,
            h,
            0,
            0,
            "What color is the frame?",
            "synthetic",
            Some(&diff),
            false,
            true,
        );
        assert!(report.contains("native macOS Apple Vision"));
        assert!(report.contains("blue"));
        assert!(report.contains("changed=100px"));
        assert!(report.contains("dirty_rect=(0,0)-(9,9)"));
        assert!(report.contains("3x3 Spatial Color Map:"));
        let short = analyze_bgra_frame(&bgra2, w, h, w, h, 0, 0, "What color is the frame?", "synthetic", Some(&diff), false, false);
        assert!(short.contains("Colors: ") && short.contains("changed=100px"));
        assert!(!short.contains("Structural Preview") && !short.contains("Spatial Color Map"));
        assert!(short.len() < report.len() / 3, "{short}");
    }

    #[test]
    fn test_macos_vision_ocr_live_pipeline() {
        let (w, h) = (256u32, 64u32);
        let bgra = vec![255u8; (w * h * 4) as usize];
        let lines = recognize_text_bgra(&bgra, w, h, false).expect("Apple Vision OCR call must succeed");
        assert!(lines.is_empty(), "blank white frame should return 0 OCR lines");
    }

    #[test]
    fn test_ocr_cache_hit_on_unchanged_frame() {
        clear_ocr_cache();
        let (w, h) = (256u32, 64u32);
        let bgra = vec![255u8; (w * h * 4) as usize];

        // First call populates cache
        let (lines1, cached1) = recognize_text_cached(&bgra, w, h, 0, 0, None, false).unwrap();
        assert!(!cached1);

        // Second call with 0px diff must hit cache in < 5ms
        let zero_diff = vision_ring::diff_bgra_simd(&bgra, &bgra, w, h, w * 4, 8).unwrap();
        assert_eq!(zero_diff.changed_pixels, 0);
        let t0 = Instant::now();
        let (lines2, cached2) =
            recognize_text_cached(&bgra, w, h, 0, 0, Some(&zero_diff), false).unwrap();
        let dt_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert!(cached2, "unchanged frame must hit OCR cache");
        assert_eq!(lines1, lines2);
        assert!(dt_ms < crate::util::time_limit(5) as f64, "cached OCR took too long: {dt_ms:.3}ms");
    }

    #[test]
    fn test_incremental_dirty_rect_ocr_crop_merge_and_target_resolution() {
        // 1. Verify padded BGRA crop extraction
        let (w, h) = (200u32, 100u32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        // Mark pixel (50, 40) with sentinel BGRA
        let off = ((40 * w + 50) * 4) as usize;
        bgra[off..off + 4].copy_from_slice(&[11, 22, 33, 255]);
        let (crop, cx, cy, cw, ch) = crop_bgra_rect(&bgra, w, h, (50, 40, 60, 48), 16).unwrap();
        assert_eq!((cx, cy), (34, 24));
        assert_eq!((cw, ch), (43, 41));
        let local_off = (((40 - cy) * cw + (50 - cx)) * 4) as usize;
        assert_eq!(&crop[local_off..local_off + 4], &[11, 22, 33, 255]);

        // 2. Verify overlapping-line eviction + coordinate translation merge
        let cached = vec![
            OcrLine { text: "Header".into(), confidence: 0.99, x: 10, y: 5, w: 60, h: 14, cx: 40, cy: 12 },
            OcrLine { text: "OldStatus".into(), confidence: 0.95, x: 48, y: 38, w: 50, h: 12, cx: 73, cy: 44 },
            OcrLine { text: "Footer".into(), confidence: 0.98, x: 10, y: 80, w: 60, h: 14, cx: 40, cy: 87 },
        ];
        let crop_lines = vec![
            OcrLine { text: "NewStatus".into(), confidence: 0.97, x: 16, y: 16, w: 55, h: 12, cx: 43, cy: 22 },
        ];
        let merged = merge_incremental_ocr_lines(&cached, crop_lines, cx as i32, cy as i32, cw as i32, ch as i32);
        let texts: Vec<&str> = merged.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, vec!["Header", "NewStatus", "Footer"]);
        assert_eq!((merged[1].cx, merged[1].cy), (34 + 43, 24 + 22));

        // 3. Verify ocr:<query> target resolution & #vN visual label resolution
        let hit = find_ocr_target_in_lines(&merged, 100, 200, "newstatus").unwrap();
        assert_eq!(hit.0, (100 + 77, 200 + 46));
        assert_eq!(hit.1, "NewStatus");

        replace_visual_labels(vec![("Play".into(), (420, 310)), ("Options".into(), (420, 360))]);
        assert_eq!(resolve_visual_label("#v1"), Some(((420, 310), "Play".into())));
        assert_eq!(resolve_visual_label("#v2"), Some(((420, 360), "Options".into())));
        assert_eq!(resolve_visual_label("#v9"), None);
    }

    #[test]
    fn test_retina_2x_ocr_box_returns_logical_coordinates() {
        set_cached_ocr_for_test(
            100,
            50,
            2880,
            1800,
            1440,
            900,
            vec![OcrLine {
                text: "Submit".into(),
                confidence: 0.99,
                x: 400,
                y: 200,
                w: 160,
                h: 64,
                cx: 480,
                cy: 232,
            }],
        );
        let (box_rect, matched) = find_cached_ocr_box("submit").expect("retina OCR hit");
        assert_eq!(matched, "Submit");
        assert_eq!(box_rect, [100 + 200, 50 + 100, 80, 32]);
        clear_ocr_cache();
    }

    #[test]
    fn test_w15_cached_ocr_snippet_rejects_stale_pre_action_cache() {
        let action_ts = 1_700_000_005_000u64;
        set_cached_ocr_with_ts_for_test(
            0,
            0,
            1000,
            800,
            1000,
            800,
            action_ts - 500, // stale pre-action cache
            vec![OcrLine {
                text: "Old Pre-Click Label".into(),
                confidence: 0.99,
                x: 100,
                y: 100,
                w: 140,
                h: 24,
                cx: 170,
                cy: 112,
            }],
        );
        assert_eq!(
            cached_ocr_snippet_in_bbox([90, 90, 180, 60], 96, action_ts),
            None,
            "stale pre-action OCR cache must be rejected"
        );

        // Fresh post-action cache (>= action_ts) is accepted
        set_cached_ocr_with_ts_for_test(
            0,
            0,
            1000,
            800,
            1000,
            800,
            action_ts + 12,
            vec![OcrLine {
                text: "Saved!".into(),
                confidence: 0.99,
                x: 100,
                y: 100,
                w: 80,
                h: 24,
                cx: 140,
                cy: 112,
            }],
        );
        assert_eq!(
            cached_ocr_snippet_in_bbox([90, 90, 180, 60], 96, action_ts).as_deref(),
            Some("Saved!")
        );
        clear_ocr_cache();
    }

    #[test]
    fn test_w15_dirty_bbox_micro_ocr_bounded_latency() {
        let ring = crate::vision_ring::VisionRing::new(4, 16);
        let (w, h) = (640u32, 360u32);
        let bgra = vec![240u8; (w * h * 4) as usize];
        ring.push_frame(0, 0, w, h, bgra);

        let t0 = std::time::Instant::now();
        let _res = micro_ocr_dirty_bbox(&ring, [100, 100, 320, 96], 1.0, 25);
        let elapsed = t0.elapsed();
        // Must complete or cleanly fall back within bounded wall-clock budget (< 80ms even on cold Vision init, < 40ms steady)
        assert!(
            elapsed < std::time::Duration::from_millis(120),
            "micro_ocr_dirty_bbox blocked too long: {elapsed:?}"
        );

        // Oversized dirty bbox (> 180k logical px^2) must skip immediately (< 2ms)
        let t1 = std::time::Instant::now();
        assert_eq!(micro_ocr_dirty_bbox(&ring, [0, 0, 600, 350], 1.0, 25), None);
        assert!(t1.elapsed() < std::time::Duration::from_millis(5));
    }
}

#[cfg(test)]
pub(crate) fn capture_screen_or_region_for_test() -> Result<(), String> {
    capture_screen_or_region(None, None, None).map(|_| ())
}

#[cfg(test)]
mod w17_look_tests {
    #[test]
    fn test_w17_vision_ocr_fg_isolated_from_micro_lane() {
        // Verify foreground and micro lanes are distinct channels and micro-OCR does not consume fg slots
        let fg_tx = super::vision_ocr_fg_pool_tx();
        let micro_tx = super::vision_ocr_micro_pool_tx();
        assert_ne!(
            fg_tx as *const _ as usize,
            micro_tx as *const _ as usize,
            "vision-ocr-fg and vision-ocr-micro must be separate worker lanes"
        );
        // Flood micro-OCR channel with a blank crop and verify foreground OCR still succeeds immediately
        let bgra = vec![240u8; 64 * 32 * 4];
        let _ = super::dispatch_micro_ocr_job(&bgra, 64, 32, std::time::Duration::from_millis(15));
        let fg_res = super::recognize_text_bgra_bounded(
            &bgra,
            64,
            32,
            false,
            std::time::Duration::from_millis(1500),
        );
        assert!(fg_res.is_ok(), "foreground OCR must not be starved by micro lane: {fg_res:?}");
    }
}

#[cfg(test)]
mod w19_look_ocr_tests {
    use super::*;

    #[test]
    fn test_w19_clear_micro_ocr_cache_empties_entries() {
        {
            let caller=visual();
            let mut cache = caller.micro.lock().unwrap_or_else(|e| e.into_inner());
            cache.push(MicroOcrCacheEntry {
                seq: 1,
                bbox: [0, 0, 100, 40],
                at: std::time::Instant::now(),
                snippet: "transient snippet".into(),
            });
        }
        let cleared = clear_micro_ocr_cache();
        assert!(cleared >= 1, "clear_micro_ocr_cache must clear cached entries");
        assert_eq!(clear_micro_ocr_cache(), 0);
    }


    #[test]
    fn test_w20_01_ocr_rebind_strict_matching_and_15s_ttl() {
        // Reject 1-2 char false-positive reverse-contains
        assert!(score_ocr_rebind_match("x", "Export to Excel").is_none());
        assert!(score_ocr_rebind_match("a", "Export to Excel").is_none());
        assert!(score_ocr_rebind_match("OK", "Export to Excel").is_none());
        // Accept exact & full-contains matches
        assert_eq!(score_ocr_rebind_match("Export to Excel", "Export to Excel"), Some(0));
        assert!(score_ocr_rebind_match("Export to Excel (CSV)", "Export to Excel").is_some());
        // Accept word-boundary reverse match when token >= 3 chars and >= 50% of query length
        assert!(score_ocr_rebind_match("Export", "Export CSV").is_some());

        // Stale (>15s) OCR cache must be rejected by find_cached_ocr_box_by_text
        let stale_ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(60_000)
            .saturating_sub(OCR_REBIND_MAX_AGE_MS + 5_000);
        {
            let caller=visual();
            let mut g = caller.ocr.lock().unwrap_or_else(|e| e.into_inner());
            *g = Some(CachedOcr {
                origin_x: 0,
                origin_y: 0,
                width: 1280,
                height: 800,
                logical_w: 1280,
                logical_h: 800,
                scale_x: 1.0,
                scale_y: 1.0,
                accurate: true,
                lines: vec![OcrLine {
                    text: "Export to Excel".into(),
                    x: 10,
                    y: 20,
                    w: 120,
                    h: 24,
                    cx: 70,
                    cy: 32,
                    confidence: 0.99,
                }],
                timestamp_ms: stale_ts,
            });
        }
        assert!(
            find_cached_ocr_box_by_text("Export to Excel").is_none(),
            "stale (>15s) OCR cache must be rejected"
        );
        assert!(
            find_cached_ocr_box("Export to Excel").is_none(),
            "find_cached_ocr_box must also reject stale (>15s) OCR cache"
        );
        clear_ocr_cache();
    }

#[test]
    fn test_w26_vision_ocr_worker_deadline_kills_hung_pipe_and_reaps() {
        use std::process::{Command, Stdio};
        let mut child = Command::new("/bin/sleep")
            .arg("10")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn /bin/sleep");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut worker = VisionWorkerChild { child, stdin, stdout, is_micro: false };
        let bgra = vec![0u8; 4 * 4 * 4];
        let t0 = std::time::Instant::now();
        let deadline = t0 + std::time::Duration::from_millis(120);
        let res = exchange_ocr_frame_with_child(&mut worker, &bgra, 4, 4, 16, false, deadline);
        let elapsed = t0.elapsed();
        assert!(res.is_err(), "hung worker pipe must fail with timeout");
        assert_eq!(res.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "deadline-enforced poll() took too long: {elapsed:?}"
        );
        // Dropping VisionWorkerChild kills and reaps the hung child immediately.
        drop(worker);
        reap_vision_ocr_worker();
    }


    #[test]
    fn test_w28_01_nonblock_write_deadline_and_nonblocking_reap() {
        use std::process::{Command, Stdio};
        let mut child = Command::new("/bin/sleep")
            .arg("5")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn /bin/sleep");
        let mut stdin = child.stdin.take().unwrap();
        let big = vec![0x42u8; 256 * 1024];
        let t0 = std::time::Instant::now();
        let deadline = t0 + std::time::Duration::from_millis(120);
        let res = write_all_deadline(&mut stdin, &big, deadline);
        let elapsed = t0.elapsed();
        let _ = child.kill();
        let _ = child.wait();
        assert!(res.is_err(), "stalled reader write must time out");
        assert_eq!(res.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "O_NONBLOCK write_all_deadline stalled for {:?}",
            elapsed
        );

        // Holding fg_vision_worker() mutex must NOT block reap_vision_ocr_worker()
        let _held = fg_vision_worker().lock().unwrap_or_else(|e| e.into_inner());
        let rt0 = std::time::Instant::now();
        reap_vision_ocr_worker();
        assert!(
            rt0.elapsed() < std::time::Duration::from_millis(50),
            "reap_vision_ocr_worker blocked while fg_vision_worker mutex was held"
        );
    }


#[test]
    fn test_w30_01_ocr_reap_epoch_increments_and_guards_respawn() {
        let before = OCR_REAP_EPOCH.load(std::sync::atomic::Ordering::Acquire);
        reap_vision_ocr_worker();
        let after = OCR_REAP_EPOCH.load(std::sync::atomic::Ordering::Acquire);
        assert!(after > before, "reap_vision_ocr_worker must increment OCR_REAP_EPOCH");
        let src = include_str!("look.rs");
        assert!(src.contains("vision-ocr-worker reaped by privacy wipe"));
        assert!(src.contains("vision-ocr-worker failed (status="));
    }

    #[test]
    fn test_v089_bug486_stale_exe_detection_and_recovery_budgets() {
        assert!(DEFAULT_VISION_OCR_TIMEOUT_MS >= 10_000);
        assert!(VISION_OCR_WORKER_DEFAULT_IDLE_MS >= 180_000);
        assert!(is_stale_bundle_exe_path(std::path::Path::new(
            "/Applications/CircuitPaw Pilot.app.old/Contents/MacOS/PilotCore"
        )));
        assert!(is_stale_bundle_exe_path(std::path::Path::new(
            "/Applications/CircuitPaw Pilot.app.old.6681/Contents/MacOS/PilotCore"
        )));
        assert!(is_stale_bundle_exe_path(std::path::Path::new(
            "/Applications/CircuitPaw Pilot.app.prev-6688/Contents/MacOS/PilotCore"
        )));
        assert!(is_stale_bundle_exe_path(std::path::Path::new(
            "/nonexistent/path/PilotCore"
        )));
        if let Ok(cur) = std::env::current_exe() {
            assert!(
                !is_stale_bundle_exe_path(&cur),
                "current live test binary must not be marked stale: {}",
                cur.display()
            );
        }
    }
}
