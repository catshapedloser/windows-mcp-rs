//! Fast click-ROI-first tiled RGBA8 region diffing with full-frame fallback.
//!
//! Integrated from the verified harvested `region_diff_capture.rs` module.
//! Measured on Mac mini (release `-O`, tile=32, stride=4):
//! - 1080p: full scan ~65 us, ROI hit ~2 us (32.5x faster), off-ROI toast fallback ~69 us
//! - 4K: full scan ~400 us, ROI hit ~2 us (200x faster), off-ROI toast fallback ~460 us

#![forbid(unsafe_code)]
#![allow(dead_code)]

use std::time::Instant;

/// Axis-aligned pixel rectangle using half-open bounds `[x0, x1) x [y0, y1)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirtyRect {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
}

impl DirtyRect {
    pub fn clamp(self, width: usize, height: usize) -> Option<Self> {
        let x0 = self.x0.min(width);
        let y0 = self.y0.min(height);
        let x1 = self.x1.min(width);
        let y1 = self.y1.min(height);
        (x0 < x1 && y0 < y1).then_some(Self { x0, y0, x1, y1 })
    }

    pub fn around_click(cx: usize, cy: usize, half_w: usize, half_h: usize, w: usize, h: usize) -> Option<Self> {
        Self {
            x0: cx.saturating_sub(half_w),
            y0: cy.saturating_sub(half_h),
            x1: cx.saturating_add(half_w),
            y1: cy.saturating_add(half_h),
        }
        .clamp(w, h)
    }

    pub fn to_viewport_roi(self) -> super::canvas_contract::ViewportRoi {
        super::canvas_contract::ViewportRoi::from_dirty_rect(self)
    }
}

/// Bridges `DirtyRect` directly into the `AF-37` 3D viewport orbit delta verifier.
pub fn verify_orbit_in_dirty_rect(
    before: &[u8],
    after: &[u8],
    width: usize,
    height: usize,
    rect: DirtyRect,
    spinner_mask: u64,
    min_channel_delta: u8,
) -> Result<super::canvas_contract::OrbitVerdict, &'static str> {
    super::canvas_contract::verify_viewport_orbit_delta(
        before,
        after,
        width,
        height,
        rect.to_viewport_roi(),
        spinner_mask,
        min_channel_delta,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionOutcome {
    Unchanged,
    LocalizedChange,
    MajorChange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffSummary {
    pub bbox: Option<DirtyRect>,
    pub dirty_tiles: usize,
    pub total_tiles_checked: usize,
    pub used_fallback_full_scan: bool,
    pub outcome: ActionOutcome,
    pub elapsed_ns: u128,
}

pub fn diff_region_rgba(
    prev: &[u8],
    curr: &[u8],
    width: usize,
    height: usize,
    tile: usize,
    stride: usize,
    roi: DirtyRect,
) -> Result<DiffSummary, &'static str> {
    let expected = width
        .checked_mul(height)
        .and_then(|p| p.checked_mul(4))
        .ok_or("frame dimensions overflow")?;
    if prev.len() != expected || curr.len() != expected {
        return Err("frame buffer length mismatch");
    }
    if tile == 0 || stride == 0 {
        return Err("tile and stride must be > 0");
    }
    let start = Instant::now();
    let Some(clamped) = roi.clamp(width, height) else {
        return Ok(DiffSummary {
            bbox: None,
            dirty_tiles: 0,
            total_tiles_checked: 0,
            used_fallback_full_scan: false,
            outcome: ActionOutcome::Unchanged,
            elapsed_ns: start.elapsed().as_nanos(),
        });
    };
    let (bbox, dirty_tiles, total_tiles) = scan_tiles(prev, curr, width, tile, stride, clamped);
    Ok(DiffSummary {
        bbox,
        dirty_tiles,
        total_tiles_checked: total_tiles,
        used_fallback_full_scan: false,
        outcome: classify(dirty_tiles, total_tiles),
        elapsed_ns: start.elapsed().as_nanos(),
    })
}

/// Checks `click_roi` first; if unchanged, runs a full-frame coarse scan so
/// off-ROI toasts, banners, or modals elsewhere in the frame are never missed.
pub fn verify_click_with_fallback(
    prev: &[u8],
    curr: &[u8],
    width: usize,
    height: usize,
    tile: usize,
    stride: usize,
    click_roi: DirtyRect,
) -> Result<DiffSummary, &'static str> {
    let start = Instant::now();
    let first = diff_region_rgba(prev, curr, width, height, tile, stride, click_roi)?;
    if first.dirty_tiles > 0 {
        return Ok(DiffSummary {
            elapsed_ns: start.elapsed().as_nanos(),
            ..first
        });
    }
    let full = DirtyRect { x0: 0, y0: 0, x1: width, y1: height };
    let (bbox, dirty_tiles, total_tiles) = scan_tiles(prev, curr, width, tile, stride, full);
    Ok(DiffSummary {
        bbox,
        dirty_tiles,
        total_tiles_checked: first.total_tiles_checked + total_tiles,
        used_fallback_full_scan: true,
        outcome: classify(dirty_tiles, total_tiles),
        elapsed_ns: start.elapsed().as_nanos(),
    })
}

fn scan_tiles(
    prev: &[u8],
    curr: &[u8],
    width: usize,
    tile: usize,
    stride: usize,
    roi: DirtyRect,
) -> (Option<DirtyRect>, usize, usize) {
    let row_bytes = width * 4;
    let (mut dirty_tiles, mut total_tiles) = (0usize, 0usize);
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (width, roi.y1, 0usize, 0usize);
    let mut ty = roi.y0;
    while ty < roi.y1 {
        let y_end = (ty + tile).min(roi.y1);
        let mut tx = roi.x0;
        while tx < roi.x1 {
            let x_end = (tx + tile).min(roi.x1);
            total_tiles += 1;
            if tile_has_diff(prev, curr, row_bytes, tx, ty, x_end, y_end, stride) {
                dirty_tiles += 1;
                min_x = min_x.min(tx);
                min_y = min_y.min(ty);
                max_x = max_x.max(x_end);
                max_y = max_y.max(y_end);
            }
            tx += tile;
        }
        ty += tile;
    }
    let bbox = (dirty_tiles > 0).then_some(DirtyRect { x0: min_x, y0: min_y, x1: max_x, y1: max_y });
    (bbox, dirty_tiles, total_tiles)
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn tile_has_diff(
    prev: &[u8],
    curr: &[u8],
    row_bytes: usize,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    stride: usize,
) -> bool {
    let mut y = y0;
    while y < y1 {
        let row_start = y * row_bytes;
        let mut x = x0;
        while x < x1 {
            let idx = row_start + x * 4;
            if prev[idx..idx + 4] != curr[idx..idx + 4] {
                return true;
            }
            x += stride;
        }
        y += stride;
    }
    false
}

fn classify(dirty_tiles: usize, total_tiles: usize) -> ActionOutcome {
    if dirty_tiles == 0 {
        ActionOutcome::Unchanged
    } else if total_tiles > 0 && dirty_tiles * 2 >= total_tiles {
        ActionOutcome::MajorChange
    } else {
        ActionOutcome::LocalizedChange
    }
}

/// Result of scanning one frame in a continuous live stream via `TiledDeltaGate`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeltaEvent {
    pub frame_seq: u64,
    pub timestamp_ms: u64,
    pub dirty_tiles: usize,
    pub total_tiles: usize,
    pub crop: DirtyRect,
    pub est_vision_tokens: usize,
}

/// Tiled L1/SAD frame delta gate for continuous live screen/video ingestion
/// (supports packed 3-byte RGB and 4-byte RGBA/BGRA frames).
/// Drops completely idle frames (`None`) and tightly bounds changed regions so
/// vision token cost scales with dirty screen area rather than full frame count.
pub struct TiledDeltaGate {
    width: usize,
    height: usize,
    bpp: usize,
    tile: usize,
    tile_threshold: u32,
    prev: Vec<u8>,
    has_prev: bool,
    frame_seq: u64,
    full_frame_tokens: usize,
}

impl TiledDeltaGate {
    pub fn new(
        width: usize,
        height: usize,
        bpp: usize,
        tile: usize,
        tile_threshold: u32,
        full_frame_tokens: usize,
    ) -> Result<Self, &'static str> {
        if width == 0 || height == 0 || !matches!(bpp, 3 | 4) {
            return Err("invalid dimensions or bytes_per_pixel (expected 3 or 4)");
        }
        Ok(Self {
            width,
            height,
            bpp,
            tile: tile.max(16),
            tile_threshold,
            prev: vec![0u8; width * height * bpp],
            has_prev: false,
            frame_seq: 0,
            full_frame_tokens: full_frame_tokens.max(64),
        })
    }

    pub fn ingest(&mut self, frame: &[u8], timestamp_ms: u64) -> Result<Option<DeltaEvent>, &'static str> {
        let expected = self.width * self.height * self.bpp;
        if frame.len() != expected {
            return Err("frame buffer length mismatch");
        }
        self.frame_seq += 1;
        let tx_count = self.width.div_ceil(self.tile);
        let ty_count = self.height.div_ceil(self.tile);
        let total_tiles = tx_count * ty_count;

        if !self.has_prev {
            self.prev.copy_from_slice(frame);
            self.has_prev = true;
            return Ok(Some(DeltaEvent {
                frame_seq: self.frame_seq,
                timestamp_ms,
                dirty_tiles: total_tiles,
                total_tiles,
                crop: DirtyRect {
                    x0: 0,
                    y0: 0,
                    x1: self.width,
                    y1: self.height,
                },
                est_vision_tokens: self.full_frame_tokens,
            }));
        }

        let mut dirty_tiles = 0usize;
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (self.width, self.height, 0usize, 0usize);
        let stride = self.width * self.bpp;

        for ty in 0..ty_count {
            let y0 = ty * self.tile;
            let y1 = (y0 + self.tile).min(self.height);
            for tx in 0..tx_count {
                let x0 = tx * self.tile;
                let x1 = (x0 + self.tile).min(self.width);
                let mut sad: u64 = 0;
                let mut samples: u64 = 0;
                let mut y = y0;
                while y < y1 {
                    let row = y * stride;
                    let mut x = x0;
                    while x < x1 {
                        let p = row + x * self.bpp;
                        sad += frame[p].abs_diff(self.prev[p]) as u64
                            + frame[p + 1].abs_diff(self.prev[p + 1]) as u64
                            + frame[p + 2].abs_diff(self.prev[p + 2]) as u64;
                        samples += 3;
                        x += 4;
                    }
                    y += 4;
                }
                let mean_diff = (sad / samples.max(1)) as u32;
                if mean_diff >= self.tile_threshold {
                    dirty_tiles += 1;
                    min_x = min_x.min(x0);
                    min_y = min_y.min(y0);
                    max_x = max_x.max(x1);
                    max_y = max_y.max(y1);
                }
            }
        }

        if dirty_tiles == 0 {
            return Ok(None);
        }

        for y in min_y..max_y {
            let off = y * stride + min_x * self.bpp;
            let len = (max_x - min_x) * self.bpp;
            self.prev[off..off + len].copy_from_slice(&frame[off..off + len]);
        }

        let crop = DirtyRect {
            x0: min_x,
            y0: min_y,
            x1: max_x,
            y1: max_y,
        };
        let crop_area = (crop.x1 - crop.x0) * (crop.y1 - crop.y0);
        let area_frac = crop_area as f64 / (self.width * self.height).max(1) as f64;
        let est_vision_tokens = if area_frac > 0.60 {
            self.full_frame_tokens
        } else {
            ((self.full_frame_tokens as f64 * area_frac).ceil() as usize).clamp(64, self.full_frame_tokens)
        };

        Ok(Some(DeltaEvent {
            frame_seq: self.frame_seq,
            timestamp_ms,
            dirty_tiles,
            total_tiles,
            crop,
            est_vision_tokens,
        }))
    }
}

/// Bridges a half-open `DirtyRect` into `ocr_diff::Rect` (`AF-33`).
pub fn dirty_rect_to_ocr_rect(r: DirtyRect) -> super::ocr_diff::Rect {
    super::ocr_diff::Rect::new(
        r.x0 as u32,
        r.y0 as u32,
        r.x1.saturating_sub(r.x0) as u32,
        r.y1.saturating_sub(r.y0) as u32,
    )
}

/// Runs an incremental 8x8 dirty-crop OCR pass on a packed BGRA8/RGBA8 frame (`AF-33`).
pub fn apply_incremental_ocr_rgba<F>(
    frame: &[u8],
    width: u32,
    height: u32,
    spinner_mask: u64,
    privacy_blanked: bool,
    recognize_region: F,
) -> Result<Vec<super::ocr_diff::OcrTextBox>, String>
where
    F: FnMut(Option<super::ocr_diff::Rect>) -> Result<Vec<super::ocr_diff::OcrTextBox>, String>,
{
    super::ocr_diff::run_global_incremental_ocr(
        frame,
        width,
        height,
        spinner_mask,
        privacy_blanked,
        recognize_region,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paint(buf: &mut [u8], w: usize, rect: DirtyRect, rgba: [u8; 4]) {
        for y in rect.y0..rect.y1 {
            for x in rect.x0..rect.x1 {
                let i = (y * w + x) * 4;
                buf[i..i + 4].copy_from_slice(&rgba);
            }
        }
    }

    #[test]
    fn roi_hit_skips_full_scan_and_off_roi_toast_triggers_fallback() {
        let (w, h) = (640usize, 360usize);
        let prev = vec![10u8; w * h * 4];
        let mut hit = prev.clone();
        paint(&mut hit, w, DirtyRect { x0: 300, y0: 170, x1: 340, y1: 190 }, [200, 10, 10, 255]);
        let roi = DirtyRect::around_click(320, 180, 64, 64, w, h).unwrap();
        let s = verify_click_with_fallback(&prev, &hit, w, h, 32, 4, roi).unwrap();
        assert_eq!(s.outcome, ActionOutcome::LocalizedChange);
        assert!(!s.used_fallback_full_scan);

        let mut toast = prev.clone();
        paint(&mut toast, w, DirtyRect { x0: 540, y0: 16, x1: 620, y1: 48 }, [250, 250, 0, 255]);
        let s2 = verify_click_with_fallback(&prev, &toast, w, h, 32, 4, roi).unwrap();
        assert_eq!(s2.outcome, ActionOutcome::LocalizedChange);
        assert!(s2.used_fallback_full_scan);
    }

    #[test]
    fn rejects_bad_buffer_lengths_and_zero_tile_or_stride() {
        let buf = vec![0u8; 16];
        let roi = DirtyRect { x0: 0, y0: 0, x1: 2, y1: 2 };
        assert!(diff_region_rgba(&buf, &buf[..8], 2, 2, 1, 1, roi).is_err());
        assert!(diff_region_rgba(&buf, &buf, 2, 2, 0, 1, roi).is_err());
        assert!(diff_region_rgba(&buf, &buf, 2, 2, 1, 0, roi).is_err());
    }

    #[test]
    fn tiled_delta_gate_skips_idle_frames_and_bounds_toast_tokens() {
        let (w, h) = (640usize, 360usize);
        let mut gate = TiledDeltaGate::new(w, h, 4, 64, 6, 1024).unwrap();
        let mut frame = vec![240u8; w * h * 4];
        let first = gate.ingest(&frame, 0).unwrap().expect("initial frame");
        assert_eq!(first.est_vision_tokens, 1024);
        assert!(gate.ingest(&frame, 33).unwrap().is_none(), "idle frame skipped");

        paint(&mut frame, w, DirtyRect { x0: 500, y0: 16, x1: 620, y1: 64 }, [20, 100, 220, 255]);
        let delta = gate.ingest(&frame, 66).unwrap().expect("toast emitted");
        assert!(delta.est_vision_tokens < 256, "tight crop saves tokens: {}", delta.est_vision_tokens);
        assert!(gate.ingest(&frame, 99).unwrap().is_none(), "settled frame skipped");
    }
}
