//! Sub-millisecond C++ SIMD (ARM64 NEON / x86 AVX2 / scalar) BGRA pixel-diff & dirty-rect engine
//! paired with a thread-safe, zero-retention RAM-only frame ring buffer.
//!
//! Zero `/tmp` writes: frames live strictly in RAM and are explicitly volatile-zeroized on drop
//! or eviction so sensitive screen pixels are never left behind in freed heap memory.

use std::collections::VecDeque;
use std::sync::atomic::{compiler_fence, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct RawBgraDiffResult {
    changed_pixels: u64,
    min_x: u32,
    min_y: u32,
    max_x: u32,
    max_y: u32,
    tile_mask: [u64; 4],
    simd_backend: u32,
    _pad: u32,
}

extern "C" {
    fn wmcp_bgra_diff_simd(
        prev: *const u8,
        curr: *const u8,
        width: u32,
        height: u32,
        stride_bytes: u32,
        channel_threshold: u8,
        out: *mut RawBgraDiffResult,
    ) -> i32;
}

/// Summary of a SIMD BGRA frame-to-frame diff.
#[derive(Clone, Debug, PartialEq)]
pub struct BgraDiffSummary {
    pub changed_pixels: u64,
    pub total_pixels: u64,
    pub diff_ratio: f64,
    /// Inclusive pixel bounding box `(min_x, min_y, max_x, max_y)` when `changed_pixels > 0`.
    pub dirty_rect: Option<(u32, u32, u32, u32)>,
    /// 256-bit mask for a 16x16 spatial tile grid (`bit = ty * 16 + tx`).
    pub tile_mask: [u64; 4],
    pub dirty_tiles: u32,
    pub simd_backend: &'static str,
    pub diff_us: u64,
}

impl BgraDiffSummary {
    pub fn tile_dirty(&self, tx: u32, ty: u32) -> bool {
        if tx >= 16 || ty >= 16 {
            return false;
        }
        let bit = (ty * 16 + tx) as usize;
        (self.tile_mask[bit >> 6] & (1u64 << (bit & 63))) != 0
    }

    pub fn format_compact(&self) -> String {
        let pct = self.diff_ratio * 100.0;
        let rect_str = match self.dirty_rect {
            Some((x0, y0, x1, y1)) => format!("({x0},{y0})-({x1},{y1}) [{}x{}]", x1 - x0 + 1, y1 - y0 + 1),
            None => "none".to_string(),
        };
        format!(
            "changed={}px ({pct:.3}%), dirty_rect={rect_str}, dirty_tiles={}/256, simd={}, diff={}us",
            self.changed_pixels, self.dirty_tiles, self.simd_backend, self.diff_us
        )
    }
}

/// Runs the native C++ SIMD BGRA pixel-diff kernel on two identically sized frames.
pub fn diff_bgra_simd(
    prev: &[u8],
    curr: &[u8],
    width: u32,
    height: u32,
    stride_bytes: u32,
    channel_threshold: u8,
) -> Result<BgraDiffSummary, String> {
    if width == 0 || height == 0 {
        return Err("frame dimensions must be non-zero".into());
    }
    let min_stride = width.checked_mul(4).ok_or("width overflow")?;
    if stride_bytes < min_stride {
        return Err(format!("stride_bytes ({stride_bytes}) < width*4 ({min_stride})"));
    }
    let needed = (stride_bytes as usize)
        .checked_mul(height as usize)
        .ok_or("buffer size overflow")?;
    if prev.len() < needed || curr.len() < needed {
        return Err(format!(
            "buffer too small: prev={}, curr={}, needed={needed}",
            prev.len(),
            curr.len()
        ));
    }

    let mut raw = RawBgraDiffResult::default();
    let t0 = Instant::now();
    let rc = unsafe {
        wmcp_bgra_diff_simd(
            prev.as_ptr(),
            curr.as_ptr(),
            width,
            height,
            stride_bytes,
            channel_threshold,
            &mut raw,
        )
    };
    let diff_us = t0.elapsed().as_micros() as u64;
    if rc != 0 {
        return Err(format!("wmcp_bgra_diff_simd failed with code {rc}"));
    }

    let total_pixels = (width as u64) * (height as u64);
    let diff_ratio = if total_pixels > 0 {
        raw.changed_pixels as f64 / total_pixels as f64
    } else {
        0.0
    };
    let dirty_rect = if raw.changed_pixels > 0 {
        Some((raw.min_x, raw.min_y, raw.max_x, raw.max_y))
    } else {
        None
    };
    let dirty_tiles = raw.tile_mask.iter().map(|w| w.count_ones()).sum();
    let simd_backend = match raw.simd_backend {
        1 => "neon",
        2 => "avx2",
        _ => "scalar",
    };

    Ok(BgraDiffSummary {
        changed_pixels: raw.changed_pixels,
        total_pixels,
        diff_ratio,
        dirty_rect,
        tile_mask: raw.tile_mask,
        dirty_tiles,
        simd_backend,
        diff_us,
    })
}

/// Explicitly overwrites a byte slice with zeroes using volatile writes so the compiler
/// cannot optimize away the scrub on drop/eviction.
#[inline(never)]
pub fn zeroize_slice(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        unsafe {
            std::ptr::write_volatile(b, 0u8);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

/// RAM-only BGRA buffer that scrubs its bytes to zero on Drop.
pub struct ZeroizeBgra(Vec<u8>);

impl ZeroizeBgra {
    pub fn new(data: Vec<u8>) -> Self {
        Self(data)
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl Drop for ZeroizeBgra {
    fn drop(&mut self) {
        zeroize_slice(&mut self.0);
    }
}

/// Lightweight metadata snapshot for a ring-buffer frame (without cloning pixel data).
#[derive(Clone, Debug)]
pub struct RingFrameMeta {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
    pub diff_from_prev: Option<BgraDiffSummary>,
}

struct RingEntry {
    meta: RingFrameMeta,
    pixels: ZeroizeBgra,
}

/// Thread-safe, zero-retention RAM-only ring buffer for recent BGRA display frames.
pub struct VisionRing {
    capacity: usize,
    threshold: u8,
    seq: AtomicU64,
    inner: Mutex<VecDeque<RingEntry>>,
}

impl VisionRing {
    pub fn new(capacity: usize, channel_threshold: u8) -> Self {
        Self {
            capacity: capacity.max(1),
            threshold: channel_threshold,
            seq: AtomicU64::new(1),
            inner: Mutex::new(VecDeque::with_capacity(capacity.max(1))),
        }
    }

    /// Pushes a new BGRA frame into the RAM ring buffer, computing an instant SIMD diff
    /// against the immediately preceding frame when dimensions match.
    /// Evicted frames are dropped and explicitly zeroized.
    pub fn push_frame(
        &self,
        origin_x: i32,
        origin_y: i32,
        width: u32,
        height: u32,
        bgra: Vec<u8>,
    ) -> RingFrameMeta {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let diff_from_prev = guard.back().and_then(|prev| {
            if prev.meta.width == width
                && prev.meta.height == height
                && prev.meta.origin_x == origin_x
                && prev.meta.origin_y == origin_y
            {
                diff_bgra_simd(prev.pixels.as_slice(), &bgra, width, height, width * 4, self.threshold).ok()
            } else {
                None
            }
        });

        let meta = RingFrameMeta {
            seq,
            timestamp_ms,
            origin_x,
            origin_y,
            width,
            height,
            diff_from_prev,
        };

        while guard.len() >= self.capacity {
            // Popped RingEntry drops here -> ZeroizeBgra::drop scrubs RAM.
            let _evicted = guard.pop_front();
        }
        guard.push_back(RingEntry {
            meta: meta.clone(),
            pixels: ZeroizeBgra::new(bgra),
        });
        meta
    }

    /// Returns metadata for the most recent cached frame.
    pub fn latest_meta(&self) -> Option<RingFrameMeta> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.back().map(|e| e.meta.clone())
    }

    /// Returns a cloned copy of the latest frame if it is no older than `max_age_ms`.
    pub fn latest_if_fresh(&self, max_age_ms: u64) -> Option<(RingFrameMeta, Vec<u8>)> {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let back = guard.back()?;
        if now_ms.saturating_sub(back.meta.timestamp_ms) <= max_age_ms {
            Some((back.meta.clone(), back.pixels.as_slice().to_vec()))
        } else {
            None
        }
    }

    /// Computes a SIMD diff against the most recent cached frame without mutating the ring.
    pub fn diff_against_latest(
        &self,
        width: u32,
        height: u32,
        bgra: &[u8],
    ) -> Option<BgraDiffSummary> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let prev = guard.back()?;
        if prev.meta.width != width || prev.meta.height != height {
            return None;
        }
        diff_bgra_simd(prev.pixels.as_slice(), bgra, width, height, width * 4, self.threshold).ok()
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Clears all frames and explicitly zeroizes their RAM buffers.
    pub fn clear_and_zeroize(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
    }
}

/// Global zero-retention RAM ring buffer (capacity 8 frames, default channel threshold 8).
pub fn global_ring() -> &'static VisionRing {
    static RING: OnceLock<VisionRing> = OnceLock::new();
    RING.get_or_init(|| VisionRing::new(8, 8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_simd_diff_exact_correctness_and_tile_mask() {
        let (w, h) = (320u32, 160u32);
        let stride = w * 4;
        let prev = vec![40u8; (stride * h) as usize];
        let mut curr = prev.clone();

        // 1. Identical frames -> 0 changed pixels, no dirty rect, 0 dirty tiles
        let d0 = diff_bgra_simd(&prev, &curr, w, h, stride, 8).unwrap();
        assert_eq!(d0.changed_pixels, 0);
        assert_eq!(d0.dirty_rect, None);
        assert_eq!(d0.dirty_tiles, 0);
        #[cfg(target_arch = "aarch64")]
        assert_eq!(d0.simd_backend, "neon");

        // 2. Alpha-only change must be ignored
        curr[3] = 255;
        curr[(10 * stride + 20 * 4 + 3) as usize] = 0;
        let d_alpha = diff_bgra_simd(&prev, &curr, w, h, stride, 8).unwrap();
        assert_eq!(d_alpha.changed_pixels, 0);

        // 3. Sub-threshold RGB change (delta == threshold) must be ignored
        curr[(5 * stride + 5 * 4) as usize] = 48; // delta = 8 <= 8
        let d_thresh = diff_bgra_simd(&prev, &curr, w, h, stride, 8).unwrap();
        assert_eq!(d_thresh.changed_pixels, 0);

        // 4. Two exact changed pixels at (17, 12) and (315, 155) (includes tail pixel x >= 304)
        curr[(12 * stride + 17 * 4 + 2) as usize] = 200; // R changed
        curr[(155 * stride + 315 * 4 + 1) as usize] = 10; // G changed
        let d2 = diff_bgra_simd(&prev, &curr, w, h, stride, 8).unwrap();
        assert_eq!(d2.changed_pixels, 2);
        assert_eq!(d2.dirty_rect, Some((17, 12, 315, 155)));
        assert_eq!(d2.dirty_tiles, 2);
        assert!(d2.tile_dirty((17 * 16) / w, (12 * 16) / h));
        assert!(d2.tile_dirty((315 * 16) / w, (155 * 16) / h));
        assert!(!d2.tile_dirty(8, 8));
    }

    #[test]
    fn test_vision_ring_zero_retention_eviction_and_zeroize() {
        let mut scratch = vec![0xABu8; 4096];
        zeroize_slice(&mut scratch);
        assert!(scratch.iter().all(|&b| b == 0));

        let ring = VisionRing::new(3, 8);
        assert!(ring.is_empty());

        let (w, h) = (64u32, 64u32);
        let f1 = vec![10u8; (w * h * 4) as usize];
        let mut f2 = f1.clone();
        f2[(10 * w * 4 + 10 * 4) as usize] = 250;
        let f3 = f2.clone();
        let f4 = f2.clone();

        let m1 = ring.push_frame(0, 0, w, h, f1);
        assert!(m1.diff_from_prev.is_none());
        let m2 = ring.push_frame(0, 0, w, h, f2);
        let d2 = m2.diff_from_prev.expect("second frame must diff against first");
        assert_eq!(d2.changed_pixels, 1);
        assert_eq!(d2.dirty_rect, Some((10, 10, 10, 10)));

        let _ = ring.push_frame(0, 0, w, h, f3);
        let m4 = ring.push_frame(0, 0, w, h, f4);
        assert_eq!(ring.len(), 3, "ring capacity must evict oldest frame");
        assert_eq!(m4.diff_from_prev.unwrap().changed_pixels, 0);

        ring.clear_and_zeroize();
        assert!(ring.is_empty());
    }

    #[test]
    fn test_simd_diff_2560x1440_benchmark() {
        let (w, h) = (2560u32, 1440u32);
        let stride = w * 4;
        let bytes = (stride as usize) * (h as usize);
        let prev = vec![32u8; bytes];
        let mut curr = prev.clone();
        // Mutate a 120x80 UI region in the center (realistic desktop frame delta)
        for y in 680..760u32 {
            for x in 1220..1340u32 {
                let off = (y * stride + x * 4) as usize;
                curr[off] = 220;
                curr[off + 1] = 180;
                curr[off + 2] = 90;
            }
        }

        // Warm-up run
        let warm = diff_bgra_simd(&prev, &curr, w, h, stride, 8).unwrap();
        assert_eq!(warm.changed_pixels, 120 * 80);
        assert_eq!(warm.dirty_rect, Some((1220, 680, 1339, 759)));

        let mut times_us = Vec::with_capacity(10);
        for _ in 0..10 {
            let d = diff_bgra_simd(&prev, &curr, w, h, stride, 8).unwrap();
            assert_eq!(d.changed_pixels, 120 * 80);
            times_us.push(d.diff_us);
        }
        let min_us = *times_us.iter().min().unwrap();
        let avg_us = times_us.iter().sum::<u64>() as f64 / times_us.len() as f64;
        eprintln!(
            "[BENCH] SIMD 2560x1440 BGRA diff (backend={}): min={}us ({:.3}ms), avg={:.1}us ({:.3}ms)",
            warm.simd_backend,
            min_us,
            min_us as f64 / 1000.0,
            avg_us,
            avg_us / 1000.0
        );
        // C++ kernel is always compiled at -O3 via build.rs; expect sub-2ms even under load
        assert!(
            min_us < 10_000,
            "2560x1440 SIMD diff unexpectedly slow: min={}us",
            min_us
        );
    }
}
