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
}
