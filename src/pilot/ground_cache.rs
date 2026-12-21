//! Local Visual Grounding Reranker & dHash Tile-Verified Zero-Crop Cache (`AF-20`).
//!
//! Eliminates slow 1.5-3.8 s 2nd VLM 2x-crop calls whenever:
//! 1. An exact `(app, target_label)` cache hit passes local 9x8 dHash verification
//!    around the cached `(x, y)` point (`Hamming <= 4`, `energy >= 96`, rejecting
//!    flat uniform backgrounds from false-matching evaporated controls), OR
//! 2. A 1-look VLM point snaps unambiguously (`score >= 0.78`, `margin >= 0.25`)
//!    onto an AX or Apple Vision OCR box using word-boundary-safe token similarity
//!    (blocking `"Add"` vs `"Address"` mid-word collisions).
//! Falls back cleanly to 2x VLM zoom crop whenever nearby twins are ambiguous or
//! targeting unlabeled icon-only canvas/toolbar controls.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Box2D {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Box2D {
    #[allow(dead_code)]
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    pub fn center(self) -> (f64, f64) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    pub fn contains_padded(self, px: f64, py: f64, pad: f64) -> bool {
        px >= self.x - pad
            && px <= self.x + self.w + pad
            && py >= self.y - pad
            && py <= self.y + self.h + pad
    }
}

#[derive(Clone, Debug)]
pub struct GroundCandidate {
    pub label: String,
    pub bbox: Box2D,
    pub source_ocr_or_ax: bool,
}

#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)]
pub enum GroundDecision {
    CacheHit { x: i64, y: i64 },
    SnappedNoSecondCrop { x: i64, y: i64, score: f64, margin: f64 },
    NeedsSecondLookCrop { crop_center: (f64, f64), reason: &'static str },
}

#[derive(Clone, Copy, Debug)]
struct CachedHit {
    x: i64,
    y: i64,
    dhash64: u64,
    last_used_seq: u64,
}

pub struct VisualGroundCache {
    max_entries: usize,
    max_hamming: u32,
    seq: u64,
    entries: HashMap<(String, String), CachedHit>,
}

/// Computes a 64-bit 9x8 luminance difference hash (dHash) plus total gradient
/// energy from a 9x8 downsampled luma patch around `(x, y)`. Rejecting flat
/// patches (`energy < 96`) prevents uniform backgrounds from false-matching.
#[allow(dead_code)]
pub fn patch_dhash_and_energy(luma_9x8: &[u8; 72]) -> (u64, u32) {
    let mut hash = 0u64;
    let mut energy = 0u32;
    let mut bit = 0u32;
    for row in 0..8 {
        let base = row * 9;
        for col in 0..8 {
            let a = luma_9x8[base + col];
            let b = luma_9x8[base + col + 1];
            if a > b {
                hash |= 1u64 << bit;
            }
            energy += a.abs_diff(b) as u32;
            bit += 1;
        }
    }
    (hash, energy)
}

const MIN_PATCH_GRADIENT_ENERGY: u32 = 96;

#[allow(dead_code)]
impl VisualGroundCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(16),
            max_hamming: 4,
            seq: 0,
            entries: HashMap::new(),
        }
    }

    fn key(app: &str, target: &str) -> (String, String) {
        (
            app.trim().to_ascii_lowercase(),
            target.trim().to_ascii_lowercase(),
        )
    }

    /// Records a verified visual hit ONLY when its local patch carries real visual
    /// structure (`energy >= 96`), preventing blank-background false positives.
    pub fn record(
        &mut self,
        app: &str,
        target: &str,
        x: i64,
        y: i64,
        dhash64: u64,
        energy: u32,
    ) -> bool {
        if energy < MIN_PATCH_GRADIENT_ENERGY {
            return false;
        }
        self.seq = self.seq.saturating_add(1);
        let k = Self::key(app, target);
        if self.entries.len() >= self.max_entries && !self.entries.contains_key(&k) {
            if let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_used_seq)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(
            k,
            CachedHit {
                x,
                y,
                dhash64,
                last_used_seq: self.seq,
            },
        );
        true
    }

    /// Returns a verified cache hit ONLY if the live patch around cached `(x, y)`
    /// has real gradient structure (`energy >= 96`) AND Hamming distance `<= 4/64`
    /// from the recorded dHash. Otherwise auto-evicts the stale entry.
    pub fn lookup_verified<F>(
        &mut self,
        app: &str,
        target: &str,
        live_patch_at: F,
    ) -> Option<(i64, i64)>
    where
        F: FnOnce(i64, i64) -> (u64, u32),
    {
        let k = Self::key(app, target);
        let (x, y, expected_hash) = {
            let e = self.entries.get(&k)?;
            (e.x, e.y, e.dhash64)
        };
        let (live_hash, live_energy) = live_patch_at(x, y);
        if live_energy >= MIN_PATCH_GRADIENT_ENERGY
            && (live_hash ^ expected_hash).count_ones() <= self.max_hamming
        {
            self.seq = self.seq.saturating_add(1);
            if let Some(e) = self.entries.get_mut(&k) {
                e.last_used_seq = self.seq;
            }
            Some((x, y))
        } else {
            self.entries.remove(&k);
            None
        }
    }

    pub fn clear(&mut self) -> usize {
        let n = self.entries.len();
        self.entries.clear();
        n
    }
}

fn split_tokens(s: &str) -> Vec<String> {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Word-boundary-safe label similarity preventing mid-word substring collisions
/// like `"Add"` matching `"Address"` or `"In"` matching `"Print"`.
pub fn label_similarity(target: &str, cand: &str) -> f64 {
    let tw = split_tokens(target);
    let cw = split_tokens(cand);
    if tw.is_empty() || cw.is_empty() {
        return 0.0;
    }
    if tw == cw {
        return 1.0;
    }
    let hits = tw.iter().filter(|w| cw.contains(w)).count();
    if hits == 0 {
        return 0.0;
    }
    if hits == tw.len() || hits == cw.len() {
        let ratio = (tw.len().min(cw.len()) as f64) / (tw.len().max(cw.len()) as f64);
        return (0.65 + 0.25 * ratio).clamp(0.0, 0.90);
    }
    (hits as f64 / tw.len().max(cw.len()) as f64).clamp(0.0, 0.70)
}

/// Single-pass visual reranker deciding whether a 1-look VLM point snaps cleanly
/// onto an unambiguous AX/OCR candidate (`score >= 0.78`, `margin >= 0.25`) or
/// requires a 2x zoom crop.
#[allow(dead_code)]
pub fn rerank_after_first_look(
    target: &str,
    first_look_pt: (f64, f64),
    candidates: &[GroundCandidate],
) -> GroundDecision {
    let mut scored: Vec<(f64, (i64, i64))> = Vec::new();
    for c in candidates {
        if !c.source_ocr_or_ax {
            continue;
        }
        let lsim = label_similarity(target, &c.label);
        if lsim < 0.50 {
            continue;
        }
        let (cx, cy) = c.bbox.center();
        let dist = (cx - first_look_pt.0).hypot(cy - first_look_pt.1);
        let in_box = c.bbox.contains_padded(first_look_pt.0, first_look_pt.1, 14.0);
        if !in_box && dist > 36.0 {
            continue;
        }
        let prox = (-dist / 28.0).exp();
        let score =
            (0.55 * lsim + 0.45 * prox + if in_box { 0.10 } else { 0.0 }).clamp(0.0, 1.0);
        scored.push((score, (cx.round() as i64, cy.round() as i64)));
    }

    if scored.is_empty() {
        return GroundDecision::NeedsSecondLookCrop {
            crop_center: first_look_pt,
            reason: "no_matching_ax_or_ocr_box",
        };
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (best_s, (bx, by)) = scored[0];
    let second_s = scored.get(1).map_or(0.0, |x| x.0);
    let margin = (best_s - second_s).max(0.0);

    if best_s >= 0.78 && (scored.len() == 1 || margin >= 0.25) {
        GroundDecision::SnappedNoSecondCrop {
            x: bx,
            y: by,
            score: best_s,
            margin,
        }
    } else {
        GroundDecision::NeedsSecondLookCrop {
            crop_center: first_look_pt,
            reason: "ambiguous_nearby_candidates",
        }
    }
}

#[allow(dead_code)]
pub fn global_ground_cache() -> &'static Mutex<VisualGroundCache> {
    static CACHE: OnceLock<Mutex<VisualGroundCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VisualGroundCache::new(256)))
}

/// Cryptographic SHA-256 hex digest of raw image bytes (reuses Pilot's zero-dep
/// pure-Rust FIPS SHA-256 engine in `local_slot_pin`).
pub fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let mut h = super::local_slot_pin::Sha256Hasher::new();
    h.update(bytes);
    h.finalize_hex().1
}

/// Fail-closed cache key for unchanged-screen live vision grounding (`Stage 5 v0.95.0`).
/// Any single-byte pixel mutation, target prompt change, model pair swap, KV epoch
/// advance, or focus/barge-in fence epoch bump produces a guaranteed cache miss.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ExactGroundKey {
    pub image_sha256: String,
    pub target_prompt: String,
    pub pair_source_id: String,
    pub kv_epoch: u64,
    pub focus_epoch: u64,
}

impl ExactGroundKey {
    pub fn from_image_bytes(
        image_bytes: &[u8],
        target_prompt: &str,
        pair_source_id: &str,
        kv_epoch: u64,
        focus_epoch: u64,
    ) -> Self {
        Self {
            image_sha256: sha256_bytes_hex(image_bytes),
            target_prompt: target_prompt.trim().to_ascii_lowercase(),
            pair_source_id: pair_source_id.trim().to_string(),
            kv_epoch,
            focus_epoch,
        }
    }
}

#[derive(Clone, Debug)]
struct ExactGroundEntry {
    reply: String,
    last_used_seq: u64,
}

/// Bounded in-memory LRU cache for exact-frame vision grounding replies.
/// Stores ONLY the short coordinate JSON reply (never raw image bytes) and flushes
/// deterministically to `0` entries on `POST /ui/privacy-wipe` or model stop.
pub struct ExactFrameGroundCache {
    max_entries: usize,
    seq: u64,
    hits: u64,
    misses: u64,
    privacy_wipes: u64,
    entries: HashMap<ExactGroundKey, ExactGroundEntry>,
}

impl ExactFrameGroundCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(16),
            seq: 0,
            hits: 0,
            misses: 0,
            privacy_wipes: 0,
            entries: HashMap::new(),
        }
    }

    pub fn lookup(&mut self, key: &ExactGroundKey) -> Option<String> {
        if let Some(entry) = self.entries.get_mut(key) {
            self.seq = self.seq.saturating_add(1);
            entry.last_used_seq = self.seq;
            self.hits = self.hits.saturating_add(1);
            Some(entry.reply.clone())
        } else {
            self.misses = self.misses.saturating_add(1);
            None
        }
    }

    pub fn record(&mut self, key: ExactGroundKey, reply: String) {
        let trimmed = reply.trim();
        if trimmed.is_empty() || key.image_sha256.is_empty() || key.target_prompt.is_empty() {
            return;
        }
        self.seq = self.seq.saturating_add(1);
        if self.entries.len() >= self.max_entries && !self.entries.contains_key(&key) {
            if let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_used_seq)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(
            key,
            ExactGroundEntry {
                reply: trimmed.to_string(),
                last_used_seq: self.seq,
            },
        );
    }

    pub fn clear(&mut self, is_privacy_wipe: bool) -> usize {
        let n = self.entries.len();
        self.entries.clear();
        if is_privacy_wipe {
            self.privacy_wipes = self.privacy_wipes.saturating_add(1);
        }
        n
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn status_json(&self) -> serde_json::Value {
        serde_json::json!({
            "entries": self.entries.len(),
            "hits": self.hits,
            "misses": self.misses,
            "privacy_wipes": self.privacy_wipes,
        })
    }
}

pub fn global_exact_ground_cache() -> &'static Mutex<ExactFrameGroundCache> {
    static EXACT_CACHE: OnceLock<Mutex<ExactFrameGroundCache>> = OnceLock::new();
    EXACT_CACHE.get_or_init(|| Mutex::new(ExactFrameGroundCache::new(128)))
}

/// Flushes BOTH the exact-frame vision grounding cache and the dHash visual cache
/// to `0` entries (invoked by `POST /ui/privacy-wipe` and warm supervisor teardown).
pub fn privacy_wipe_global_ground_cache() -> usize {
    let exact_wiped = global_exact_ground_cache()
        .lock()
        .map(|mut c| c.clear(true))
        .unwrap_or(0);
    let visual_wiped = global_ground_cache()
        .lock()
        .map(|mut c| c.clear())
        .unwrap_or(0);
    exact_wiped.saturating_add(visual_wiped)
}

pub fn ground_cache_status_json() -> serde_json::Value {
    global_exact_ground_cache()
        .lock()
        .map(|c| c.status_json())
        .unwrap_or_else(|_| serde_json::json!({"entries": 0, "hits": 0, "misses": 0, "privacy_wipes": 0}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_hits_on_small_dhash_jitter_rejects_flat_background_and_evicts_on_shift() {
        let mut cache = VisualGroundCache::new(64);
        let flat = [24u8; 72];
        let (flat_h, flat_e) = patch_dhash_and_energy(&flat);
        assert!(!cache.record("Blender", "Empty", 10, 10, flat_h, flat_e));

        let mut icon = [20u8; 72];
        for r in 0..8 {
            for c in 0..9 {
                icon[r * 9 + c] = if (r + c) % 2 == 0 { 220 } else { 30 };
            }
        }
        let (icon_h, icon_e) = patch_dhash_and_energy(&icon);
        assert!(cache.record("Blender", "Extrude Region", 42, 318, icon_h, icon_e));

        let jitter_h = icon_h ^ 0b101;
        assert_eq!(
            cache.lookup_verified("Blender", "Extrude Region", |_, _| (jitter_h, icon_e)),
            Some((42, 318))
        );

        assert_eq!(
            cache.lookup_verified("Blender", "Extrude Region", |_, _| (!icon_h, icon_e)),
            None
        );
        assert_eq!(
            cache.lookup_verified("Blender", "Extrude Region", |_, _| (icon_h, icon_e)),
            None
        );
    }

    #[test]
    fn reranker_skips_second_crop_on_unambiguous_ocr_box_and_blocks_midword_collisions() {
        let cands = vec![
            GroundCandidate {
                label: "Export Mesh".into(),
                bbox: Box2D::new(500.0, 120.0, 96.0, 28.0),
                source_ocr_or_ax: true,
            },
            GroundCandidate {
                label: "Import Mesh".into(),
                bbox: Box2D::new(380.0, 120.0, 96.0, 28.0),
                source_ocr_or_ax: true,
            },
            GroundCandidate {
                label: "Address".into(),
                bbox: Box2D::new(100.0, 120.0, 90.0, 28.0),
                source_ocr_or_ax: true,
            },
        ];
        match rerank_after_first_look("Export Mesh", (535.0, 130.0), &cands) {
            GroundDecision::SnappedNoSecondCrop { x, y, score, .. } => {
                assert_eq!((x, y), (548, 134));
                assert!(score >= 0.85);
            }
            other => panic!("expected snap, got {other:?}"),
        }

        assert!(matches!(
            rerank_after_first_look("Add", (145.0, 134.0), &cands),
            GroundDecision::NeedsSecondLookCrop {
                reason: "no_matching_ax_or_ocr_box",
                ..
            }
        ));

        let twins = vec![
            GroundCandidate {
                label: "Add".into(),
                bbox: Box2D::new(200.0, 200.0, 40.0, 24.0),
                source_ocr_or_ax: true,
            },
            GroundCandidate {
                label: "Add".into(),
                bbox: Box2D::new(200.0, 226.0, 40.0, 24.0),
                source_ocr_or_ax: true,
            },
        ];
        assert!(matches!(
            rerank_after_first_look("Add", (220.0, 224.0), &twins),
            GroundDecision::NeedsSecondLookCrop {
                reason: "ambiguous_nearby_candidates",
                ..
            }
        ));

        assert!(matches!(
            rerank_after_first_look("Bevel Icon", (42.0, 400.0), &cands),
            GroundDecision::NeedsSecondLookCrop {
                reason: "no_matching_ax_or_ocr_box",
                ..
            }
        ));
    }

    #[test]
    fn test_v095_exact_frame_ground_cache_keyed_fail_closed_and_privacy_wiped() {
        let mut cache = ExactFrameGroundCache::new(32);
        let img_a = b"PNG-FRAME-A-PIXELS-0001";
        let img_b = b"PNG-FRAME-A-PIXELS-0002"; // 1-byte pixel mutation

        let k1 = ExactGroundKey::from_image_bytes(img_a, "the Continue button", "v4-gs3", 1, 0);
        assert_eq!(cache.lookup(&k1), None);
        cache.record(k1.clone(), r#"{"x":700,"y":598}"#.to_string());

        // Exact same frame + prompt (case/trim insensitive) + pair + kv_epoch + focus_epoch -> HIT
        let k1_same =
            ExactGroundKey::from_image_bytes(img_a, "  The Continue Button ", "v4-gs3", 1, 0);
        assert_eq!(cache.lookup(&k1_same).as_deref(), Some(r#"{"x":700,"y":598}"#));

        // 1-byte pixel diff -> fail-closed MISS
        let k_diff_px = ExactGroundKey::from_image_bytes(img_b, "the Continue button", "v4-gs3", 1, 0);
        assert_eq!(cache.lookup(&k_diff_px), None);

        // Different target prompt -> MISS
        let k_diff_tgt = ExactGroundKey::from_image_bytes(img_a, "the Cancel button", "v4-gs3", 1, 0);
        assert_eq!(cache.lookup(&k_diff_tgt), None);

        // Model pair swap -> MISS
        let k_diff_pair = ExactGroundKey::from_image_bytes(img_a, "the Continue button", "v5-gs4", 1, 0);
        assert_eq!(cache.lookup(&k_diff_pair), None);

        // KV epoch advance -> MISS
        let k_diff_kv = ExactGroundKey::from_image_bytes(img_a, "the Continue button", "v4-gs3", 2, 0);
        assert_eq!(cache.lookup(&k_diff_kv), None);

        // Focus hijack / voice barge-in epoch bump -> MISS
        let k_diff_focus = ExactGroundKey::from_image_bytes(img_a, "the Continue button", "v4-gs3", 1, 1);
        assert_eq!(cache.lookup(&k_diff_focus), None);

        // Privacy wipe -> flushes to 0 entries and misses immediately
        assert_eq!(cache.clear(true), 1);
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.lookup(&k1), None);
        let st = cache.status_json();
        assert_eq!(st["entries"], 0);
        assert_eq!(st["hits"], 1);
        assert_eq!(st["privacy_wipes"], 1);
    }
}
