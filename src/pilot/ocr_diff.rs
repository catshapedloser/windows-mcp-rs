//! Zero-Copy Dirty-Region Incremental OCR Map (`AF-33`).
//!
//! Unites 8x8 tile hashes (`[u64; 64]`) and `AF-17` spinner bitmasks (`spinner_mask: u64`)
//! with a persistent spatial OCR box cache so only dirty screen regions re-run OCR:
//! 1) Privacy fail-closed: `privacy_blanked == true` wipes every cached OCR box immediately
//!    (`DropPrivacyBlanked`) and bumps monotonic `generation` to reject stale async commits.
//! 2) Spinner immunity: tiles set in `spinner_mask` are skipped (`0 ms` OCR on loaders).
//! 3) Padded bounding-box cropping (`pad_px = 16`) + exact box-intersection eviction
//!    prevents cut-off lines and ghost/duplicate boxes across tile boundaries.
//! 4) Automatic full-frame fallback on cold cache, screen resize, or dirty area `>= 45%`.

#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};

pub const GRID: usize = 8;
pub const TILES: usize = GRID * GRID;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub const fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }

    pub const fn x2(self) -> u32 {
        self.x.saturating_add(self.w)
    }

    pub const fn y2(self) -> u32 {
        self.y.saturating_add(self.h)
    }

    pub const fn area(self) -> u64 {
        (self.w as u64).saturating_mul(self.h as u64)
    }

    pub const fn intersects(self, other: Self) -> bool {
        self.x < other.x2() && other.x < self.x2() && self.y < other.y2() && other.y < self.y2()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OcrTextBox {
    pub text: String,
    pub rect: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OcrWorkPlan {
    DropPrivacyBlanked,
    CacheHitZeroOcr { cached_boxes: usize },
    DirtyCropOcr {
        crop: Rect,
        dirty_tiles: usize,
        area_pct: u8,
    },
    FullFrameOcr { reason: &'static str },
}

/// Computes deterministic 8x8 tile FNV-1a hashes over a packed BGRA8/RGBA8 frame.
pub fn compute_tile_hashes_8x8(bgra: &[u8], w: u32, h: u32) -> [u64; TILES] {
    let mut hashes = [0xcbf2_9ce4_8422_2325u64; TILES];
    let width = w as usize;
    let height = h as usize;
    let Some(stride) = width.checked_mul(4) else {
        return hashes;
    };
    let Some(needed) = stride.checked_mul(height) else {
        return hashes;
    };
    if width == 0 || height == 0 || bgra.len() < needed {
        return hashes;
    }
    let tw = (width / GRID).max(1);
    let th = (height / GRID).max(1);
    for ty in 0..GRID {
        let y0 = (ty * th).min(height);
        let y1 = if ty + 1 == GRID {
            height
        } else {
            ((ty + 1) * th).min(height)
        };
        for tx in 0..GRID {
            let x0 = (tx * tw).min(width);
            let x1 = if tx + 1 == GRID {
                width
            } else {
                ((tx + 1) * tw).min(width)
            };
            let mut hv = hashes[ty * GRID + tx];
            let mut y = y0;
            while y < y1 {
                let row = y * stride;
                let mut x = x0;
                while x < x1 {
                    let off = row + x * 4;
                    let px = u32::from_le_bytes([
                        bgra[off],
                        bgra[off + 1],
                        bgra[off + 2],
                        bgra[off + 3],
                    ]);
                    hv ^= u64::from(px);
                    hv = hv.wrapping_mul(0x0100_0000_01b3);
                    x += 4;
                }
                y += 4;
            }
            hashes[ty * GRID + tx] = hv;
        }
    }
    hashes
}

pub struct IncrementalOcrMap {
    pad_px: u32,
    full_fallback_pct: u8,
    screen_w: u32,
    screen_h: u32,
    generation: u64,
    last_hashes: Option<[u64; TILES]>,
    boxes: Vec<OcrTextBox>,
    cache_hits: u64,
    dirty_crop_runs: u64,
    full_frame_runs: u64,
    privacy_drops: u64,
    last_area_pct: u8,
}

impl Default for IncrementalOcrMap {
    fn default() -> Self {
        Self::new(16, 45)
    }
}

impl IncrementalOcrMap {
    pub fn new(pad_px: u32, full_fallback_pct: u8) -> Self {
        Self {
            pad_px: pad_px.min(64),
            full_fallback_pct: full_fallback_pct.clamp(20, 80),
            screen_w: 0,
            screen_h: 0,
            generation: 1,
            last_hashes: None,
            boxes: Vec::new(),
            cache_hits: 0,
            dirty_crop_runs: 0,
            full_frame_runs: 0,
            privacy_drops: 0,
            last_area_pct: 0,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn boxes(&self) -> &[OcrTextBox] {
        &self.boxes
    }

    pub fn clear(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.last_hashes = None;
        self.boxes.clear();
        self.last_area_pct = 0;
    }

    /// Computes minimal OCR work from 8x8 tile hashes and optional `AF-17` spinner bitmask.
    pub fn plan_ocr(
        &mut self,
        screen_w: u32,
        screen_h: u32,
        tile_hashes: &[u64; TILES],
        spinner_mask: u64,
        privacy_blanked: bool,
    ) -> OcrWorkPlan {
        if privacy_blanked {
            self.clear();
            self.privacy_drops = self.privacy_drops.saturating_add(1);
            return OcrWorkPlan::DropPrivacyBlanked;
        }
        if screen_w == 0 || screen_h == 0 {
            self.clear();
            self.full_frame_runs = self.full_frame_runs.saturating_add(1);
            return OcrWorkPlan::FullFrameOcr {
                reason: "invalid_dimensions",
            };
        }
        if self.screen_w != screen_w || self.screen_h != screen_h {
            self.clear();
            self.screen_w = screen_w;
            self.screen_h = screen_h;
            self.full_frame_runs = self.full_frame_runs.saturating_add(1);
            return OcrWorkPlan::FullFrameOcr {
                reason: "screen_resized",
            };
        }
        let Some(prev) = self.last_hashes else {
            self.full_frame_runs = self.full_frame_runs.saturating_add(1);
            return OcrWorkPlan::FullFrameOcr {
                reason: "cold_cache",
            };
        };

        let mut min_tx = GRID;
        let mut max_tx = 0usize;
        let mut min_ty = GRID;
        let mut max_ty = 0usize;
        let mut dirty_tiles = 0usize;

        for idx in 0..TILES {
            if (spinner_mask & (1u64 << idx)) != 0 {
                continue;
            }
            if tile_hashes[idx] != prev[idx] {
                let tx = idx % GRID;
                let ty = idx / GRID;
                min_tx = min_tx.min(tx);
                max_tx = max_tx.max(tx);
                min_ty = min_ty.min(ty);
                max_ty = max_ty.max(ty);
                dirty_tiles += 1;
            }
        }

        if dirty_tiles == 0 {
            self.cache_hits = self.cache_hits.saturating_add(1);
            self.last_area_pct = 0;
            return OcrWorkPlan::CacheHitZeroOcr {
                cached_boxes: self.boxes.len(),
            };
        }

        let tw = (screen_w / GRID as u32).max(1);
        let th = (screen_h / GRID as u32).max(1);
        let raw_x0 = (min_tx as u32).saturating_mul(tw);
        let raw_y0 = (min_ty as u32).saturating_mul(th);
        let raw_x1 = if max_tx + 1 == GRID {
            screen_w
        } else {
            ((max_tx + 1) as u32).saturating_mul(tw).min(screen_w)
        };
        let raw_y1 = if max_ty + 1 == GRID {
            screen_h
        } else {
            ((max_ty + 1) as u32).saturating_mul(th).min(screen_h)
        };

        let x0 = raw_x0.saturating_sub(self.pad_px);
        let y0 = raw_y0.saturating_sub(self.pad_px);
        let x1 = raw_x1.saturating_add(self.pad_px).min(screen_w);
        let y1 = raw_y1.saturating_add(self.pad_px).min(screen_h);
        let crop = Rect::new(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0));

        let screen_area = (screen_w as u64).saturating_mul(screen_h as u64).max(1);
        let area_pct = ((crop.area().saturating_mul(100)) / screen_area).min(100) as u8;
        self.last_area_pct = area_pct;
        if area_pct >= self.full_fallback_pct {
            self.full_frame_runs = self.full_frame_runs.saturating_add(1);
            OcrWorkPlan::FullFrameOcr {
                reason: "dirty_area_exceeds_threshold",
            }
        } else {
            self.dirty_crop_runs = self.dirty_crop_runs.saturating_add(1);
            OcrWorkPlan::DirtyCropOcr {
                crop,
                dirty_tiles,
                area_pct,
            }
        }
    }

    pub fn commit_full_frame(
        &mut self,
        captured_gen: u64,
        tile_hashes: [u64; TILES],
        boxes: Vec<OcrTextBox>,
    ) -> bool {
        if captured_gen != self.generation {
            return false;
        }
        self.last_hashes = Some(tile_hashes);
        self.boxes = boxes;
        true
    }

    /// Evicts any cached box intersecting `crop` (preventing ghost/duplicate text) and
    /// splices freshly recognized boxes from `crop`. Rejects stale async commits from older
    /// generations after a privacy wipe or screen resize.
    pub fn commit_dirty_crop(
        &mut self,
        captured_gen: u64,
        tile_hashes: [u64; TILES],
        crop: Rect,
        fresh_boxes: Vec<OcrTextBox>,
    ) -> bool {
        if captured_gen != self.generation || self.last_hashes.is_none() {
            return false;
        }
        self.boxes.retain(|b| !b.rect.intersects(crop));
        self.boxes.extend(fresh_boxes);
        self.last_hashes = Some(tile_hashes);
        true
    }

    pub fn status_json(&self) -> Value {
        json!({
            "pad_px": self.pad_px,
            "full_fallback_pct": self.full_fallback_pct,
            "screen_w": self.screen_w,
            "screen_h": self.screen_h,
            "generation": self.generation,
            "cached_boxes": self.boxes.len(),
            "cache_hits": self.cache_hits,
            "dirty_crop_runs": self.dirty_crop_runs,
            "full_frame_runs": self.full_frame_runs,
            "privacy_drops": self.privacy_drops,
            "last_area_pct": self.last_area_pct,
        })
    }
}

pub fn global_ocr_map() -> &'static Mutex<IncrementalOcrMap> {
    static MAP: OnceLock<Mutex<IncrementalOcrMap>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(IncrementalOcrMap::default()))
}

pub fn wipe_global_ocr_map() {
    if let Ok(mut m) = global_ocr_map().lock() {
        m.clear();
    }
}

pub fn ocr_diff_status_json() -> Value {
    global_ocr_map()
        .lock()
        .map(|m| m.status_json())
        .unwrap_or_else(|_| json!({}))
}

/// Runs an incremental BGRA OCR pass through `global_ocr_map()` across macOS/Windows/Linux.
pub fn run_global_incremental_ocr<F>(
    bgra: &[u8],
    w: u32,
    h: u32,
    spinner_mask: u64,
    privacy_blanked: bool,
    mut recognize_region: F,
) -> Result<Vec<OcrTextBox>, String>
where
    F: FnMut(Option<Rect>) -> Result<Vec<OcrTextBox>, String>,
{
    if privacy_blanked {
        let mut map = global_ocr_map()
            .lock()
            .map_err(|_| "ocr_diff lock poisoned".to_string())?;
        let _ = map.plan_ocr(w, h, &[0u64; TILES], spinner_mask, true);
        return Ok(Vec::new());
    }
    let tile_hashes = compute_tile_hashes_8x8(bgra, w, h);
    let (captured_gen, plan) = {
        let mut map = global_ocr_map()
            .lock()
            .map_err(|_| "ocr_diff lock poisoned".to_string())?;
        let plan = map.plan_ocr(w, h, &tile_hashes, spinner_mask, privacy_blanked);
        let gen_id = map.generation();
        if matches!(plan, OcrWorkPlan::CacheHitZeroOcr { .. }) {
            return Ok(map.boxes().to_vec());
        }
        if matches!(plan, OcrWorkPlan::DropPrivacyBlanked) {
            return Ok(Vec::new());
        }
        (gen_id, plan)
    };
    match plan {
        OcrWorkPlan::DirtyCropOcr { crop, .. } => {
            let fresh = recognize_region(Some(crop))?;
            let mut map = global_ocr_map()
                .lock()
                .map_err(|_| "ocr_diff lock poisoned".to_string())?;
            if map.commit_dirty_crop(captured_gen, tile_hashes, crop, fresh) {
                Ok(map.boxes().to_vec())
            } else {
                Ok(Vec::new())
            }
        }
        OcrWorkPlan::FullFrameOcr { .. } => {
            let fresh = recognize_region(None)?;
            let mut map = global_ocr_map()
                .lock()
                .map_err(|_| "ocr_diff lock poisoned".to_string())?;
            if map.commit_full_frame(captured_gen, tile_hashes, fresh) {
                Ok(map.boxes().to_vec())
            } else {
                Ok(Vec::new())
            }
        }
        OcrWorkPlan::CacheHitZeroOcr { .. } | OcrWorkPlan::DropPrivacyBlanked => Ok(Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splices_dirty_crop_skips_spinners_evicts_intersections_and_wipes_on_privacy_or_resize() {
        let mut map = IncrementalOcrMap::new(16, 45);
        let h0 = [0x1111u64; TILES];

        assert_eq!(
            map.plan_ocr(1600, 1000, &h0, 0, false),
            OcrWorkPlan::FullFrameOcr {
                reason: "screen_resized"
            }
        );
        let gen = map.generation();
        assert!(map.commit_full_frame(
            gen,
            h0,
            vec![
                OcrTextBox {
                    text: "Inbox".into(),
                    rect: Rect::new(40, 40, 80, 24)
                },
                OcrTextBox {
                    text: "Draft 15".into(),
                    rect: Rect::new(220, 140, 90, 24)
                },
                OcrTextBox {
                    text: "Footer".into(),
                    rect: Rect::new(1300, 920, 120, 24)
                },
            ],
        ));

        let mut h_spin = h0;
        h_spin[63] = 0x9999;
        assert_eq!(
            map.plan_ocr(1600, 1000, &h_spin, 1u64 << 63, false),
            OcrWorkPlan::CacheHitZeroOcr { cached_boxes: 3 }
        );

        let mut h_edit = h0;
        h_edit[9] = 0xCAFE;
        let crop = match map.plan_ocr(1600, 1000, &h_edit, 0, false) {
            OcrWorkPlan::DirtyCropOcr {
                crop,
                dirty_tiles: 1,
                area_pct,
            } => {
                assert!(area_pct <= 5, "expected tiny crop, got {area_pct}%");
                assert_eq!(crop, Rect::new(184, 109, 232, 157));
                crop
            }
            other => panic!("expected DirtyCropOcr, got {other:?}"),
        };
        assert!(map.commit_dirty_crop(
            gen,
            h_edit,
            crop,
            vec![OcrTextBox {
                text: "Draft 50".into(),
                rect: Rect::new(220, 140, 90, 24)
            }],
        ));
        let texts: Vec<&str> = map.boxes().iter().map(|b| b.text.as_str()).collect();
        assert_eq!(texts, vec!["Inbox", "Footer", "Draft 50"]);

        let mut h_big = h_edit;
        h_big[0] = 0xAAAA;
        h_big[63] = 0xBBBB;
        assert_eq!(
            map.plan_ocr(1600, 1000, &h_big, 0, false),
            OcrWorkPlan::FullFrameOcr {
                reason: "dirty_area_exceeds_threshold"
            }
        );

        assert_eq!(
            map.plan_ocr(1600, 1000, &h_edit, 0, true),
            OcrWorkPlan::DropPrivacyBlanked
        );
        assert!(map.boxes().is_empty());
        assert!(!map.commit_dirty_crop(
            gen,
            h_edit,
            crop,
            vec![OcrTextBox {
                text: "Leaked".into(),
                rect: Rect::new(1, 1, 10, 10)
            }]
        ));
        assert!(map.boxes().is_empty());
    }

    #[test]
    fn compute_tile_hashes_8x8_localizes_single_tile_mutation() {
        let (w, h) = (320u32, 160u32);
        let mut buf = vec![0x20u8; (w * h * 4) as usize];
        let h0 = compute_tile_hashes_8x8(&buf, w, h);
        // Mutate pixel inside tile (tx=2, ty=1) => x in [80..120), y in [20..40)
        let off = ((24 * w + 88) * 4) as usize;
        buf[off] = 0xFF;
        let h1 = compute_tile_hashes_8x8(&buf, w, h);
        let changed: Vec<usize> = (0..TILES).filter(|&i| h0[i] != h1[i]).collect();
        assert_eq!(changed, vec![GRID + 2]);
    }

    #[test]
    fn privacy_blanked_short_circuits_before_hashing_and_clears_cached_boxes() {
        let (w, h) = (320u32, 160u32);
        let buf = vec![0x33u8; (w * h * 4) as usize];
        wipe_global_ocr_map();
        let seeded = run_global_incremental_ocr(&buf, w, h, 0, false, |_| {
            Ok(vec![OcrTextBox {
                text: "Visible".into(),
                rect: Rect::new(4, 4, 40, 20),
            }])
        })
        .unwrap();
        assert_eq!(seeded.len(), 1);

        let before_drops = ocr_diff_status_json()["privacy_drops"].as_u64().unwrap_or(0);
        let mut ocr_called = false;
        let dropped = run_global_incremental_ocr(&[], w, h, 0, true, |_| {
            ocr_called = true;
            Ok(vec![OcrTextBox {
                text: "Secret".into(),
                rect: Rect::new(0, 0, 10, 10),
            }])
        })
        .unwrap();
        assert!(!ocr_called, "privacy_blanked must not invoke OCR");
        assert!(dropped.is_empty());
        let st = ocr_diff_status_json();
        assert_eq!(st["cached_boxes"].as_u64(), Some(0));
        assert!(st["privacy_drops"].as_u64().unwrap_or(0) > before_drops);
    }
}
