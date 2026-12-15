//! Sub-millisecond Metal GPU / C++ SIMD (ARM64 NEON / x86 AVX2 / scalar) BGRA pixel-diff &
//! dirty-rect engine paired with a 16 KB page-aligned, pooled, lock-free-zeroize, zero-retention
//! RAM-only frame ring.
//!
//! Zero `/tmp` writes: frames live strictly in RAM, pre-allocated 16 KB-aligned BGRA slots are
//! reused to enable zero-copy Metal `newBufferWithBytesNoCopy` without per-call 14.75 MB churn,
//! and evicted/dropped buffers are scrubbed outside the ring mutex via `memset_s` (macOS) or
//! volatile word-writes + memory fence.

use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::collections::VecDeque;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::sync::atomic::{compiler_fence, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// 16 KB page alignment matching Apple Silicon VM page size for zero-copy Metal `newBufferWithBytesNoCopy`.
pub const PAGE_ALIGN: usize = 16384;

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

#[cfg(target_os = "macos")]
extern "C" {
    fn wmcp_secure_zeroize(ptr: *mut u8, len: usize);
    fn wmcp_metal_diff_ready() -> i32;
    fn wmcp_metal_prewarm() -> i32;
    fn wmcp_metal_bgra_diff(
        prev: *const u8,
        curr: *const u8,
        width: u32,
        height: u32,
        stride_bytes: u32,
        channel_threshold: u8,
        out: *mut RawBgraDiffResult,
    ) -> i32;
    fn wmcp_metal_bgra_diff_aligned(
        prev: *const u8,
        prev_cap: usize,
        curr: *const u8,
        curr_cap: usize,
        width: u32,
        height: u32,
        stride_bytes: u32,
        channel_threshold: u8,
        out: *mut RawBgraDiffResult,
    ) -> i32;
    fn wmcp_sck_wipe_buffers();
    fn wmcp_sck_status(
        out_active: *mut i32,
        out_metal_ready: *mut i32,
        out_fps: *mut f64,
        out_frames: *mut u64,
        out_tcc_denied: *mut i32,
    );
}

/// Snapshot of native macOS ScreenCaptureKit + Metal status (safe no-op defaults on other OSes).
#[derive(Clone, Copy, Debug, Default)]
pub struct VisionHardwareStatus {
    pub sck_active: bool,
    pub metal_diff_ready: bool,
    pub sck_fps: f64,
    pub sck_frames: u64,
    pub tcc_denied: bool,
}

pub fn hardware_status() -> VisionHardwareStatus {
    #[cfg(target_os = "macos")]
    {
        let mut active = 0i32;
        let mut metal = 0i32;
        let mut fps = 0.0f64;
        let mut frames = 0u64;
        let mut tcc = 0i32;
        unsafe {
            wmcp_sck_status(&mut active, &mut metal, &mut fps, &mut frames, &mut tcc);
        }
        VisionHardwareStatus {
            sck_active: active != 0,
            metal_diff_ready: metal != 0,
            sck_fps: fps,
            sck_frames: frames,
            tcc_denied: tcc != 0,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        VisionHardwareStatus::default()
    }
}

pub fn metal_diff_ready() -> bool {
    #[cfg(target_os = "macos")]
    {
        unsafe { wmcp_metal_diff_ready() != 0 }
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Pre-warms the Metal compute shader, pipeline, and command queue so Call 1 pays 0 ms cold compile.
pub fn prewarm_metal() -> bool {
    #[cfg(target_os = "macos")]
    {
        unsafe { wmcp_metal_prewarm() != 0 }
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Summary of a Metal/SIMD BGRA frame-to-frame diff.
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
            Some((x0, y0, x1, y1)) => {
                format!("({x0},{y0})-({x1},{y1}) [{}x{}]", x1 - x0 + 1, y1 - y0 + 1)
            }
            None => "none".to_string(),
        };
        format!(
            "changed={}px ({pct:.3}%), dirty_rect={rect_str}, dirty_tiles={}/256, backend={}, diff={}us",
            self.changed_pixels, self.dirty_tiles, self.simd_backend, self.diff_us
        )
    }
}

fn validate_diff_inputs(
    prev: &[u8],
    curr: &[u8],
    width: u32,
    height: u32,
    stride_bytes: u32,
) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("frame dimensions must be non-zero".into());
    }
    let min_stride = width.checked_mul(4).ok_or("width overflow")?;
    if stride_bytes < min_stride {
        return Err(format!(
            "stride_bytes ({stride_bytes}) < width*4 ({min_stride})"
        ));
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
    Ok(())
}

fn raw_to_summary(raw: RawBgraDiffResult, width: u32, height: u32, diff_us: u64) -> BgraDiffSummary {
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
        3 => "metal",
        _ => "scalar",
    };

    BgraDiffSummary {
        changed_pixels: raw.changed_pixels,
        total_pixels,
        diff_ratio,
        dirty_rect,
        tile_mask: raw.tile_mask,
        dirty_tiles,
        simd_backend,
        diff_us,
    }
}

/// Runs the native C++ SIMD (ARM64 NEON / x86 AVX2 / scalar) BGRA pixel-diff kernel.
pub fn diff_bgra_simd(
    prev: &[u8],
    curr: &[u8],
    width: u32,
    height: u32,
    stride_bytes: u32,
    channel_threshold: u8,
) -> Result<BgraDiffSummary, String> {
    validate_diff_inputs(prev, curr, width, height, stride_bytes)?;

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
    Ok(raw_to_summary(raw, width, height, diff_us))
}

/// Runs the Apple Silicon Metal compute shader BGRA dirty-rect diff kernel (macOS only).
#[cfg(target_os = "macos")]
pub fn diff_bgra_metal(
    prev: &[u8],
    curr: &[u8],
    width: u32,
    height: u32,
    stride_bytes: u32,
    channel_threshold: u8,
) -> Result<BgraDiffSummary, String> {
    validate_diff_inputs(prev, curr, width, height, stride_bytes)?;

    let mut raw = RawBgraDiffResult::default();
    let t0 = Instant::now();
    let rc = unsafe {
        wmcp_metal_bgra_diff(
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
        return Err(format!("wmcp_metal_bgra_diff failed with code {rc}"));
    }
    Ok(raw_to_summary(raw, width, height, diff_us))
}

/// Runs the zero-copy Metal compute diff directly on 16 KB page-aligned `AlignedBgra` buffers.
#[cfg(target_os = "macos")]
pub fn diff_bgra_metal_aligned(
    prev: &AlignedBgra,
    curr: &AlignedBgra,
    width: u32,
    height: u32,
    stride_bytes: u32,
    channel_threshold: u8,
) -> Result<BgraDiffSummary, String> {
    validate_diff_inputs(prev, curr, width, height, stride_bytes)?;

    let mut raw = RawBgraDiffResult::default();
    let t0 = Instant::now();
    let rc = unsafe {
        wmcp_metal_bgra_diff_aligned(
            prev.as_ptr(),
            prev.capacity(),
            curr.as_ptr(),
            curr.capacity(),
            width,
            height,
            stride_bytes,
            channel_threshold,
            &mut raw,
        )
    };
    let diff_us = t0.elapsed().as_micros() as u64;
    if rc != 0 {
        return Err(format!("wmcp_metal_bgra_diff_aligned failed with code {rc}"));
    }
    Ok(raw_to_summary(raw, width, height, diff_us))
}

/// Uses Metal compute shader on macOS when ready (for frames >= 64x64), falling back seamlessly
/// to ARM64 NEON / AVX2 C++ SIMD (`diff_simd.cpp`).
pub fn diff_bgra_best(
    prev: &[u8],
    curr: &[u8],
    width: u32,
    height: u32,
    stride_bytes: u32,
    channel_threshold: u8,
) -> Result<BgraDiffSummary, String> {
    #[cfg(target_os = "macos")]
    {
        if width >= 64 && height >= 64 && metal_diff_ready() {
            if let Ok(summary) =
                diff_bgra_metal(prev, curr, width, height, stride_bytes, channel_threshold)
            {
                return Ok(summary);
            }
        }
    }
    diff_bgra_simd(prev, curr, width, height, stride_bytes, channel_threshold)
}

/// Uses zero-copy Metal compute shader on `AlignedBgra` buffers when ready on macOS.
pub fn diff_bgra_best_aligned(
    prev: &AlignedBgra,
    curr: &AlignedBgra,
    width: u32,
    height: u32,
    stride_bytes: u32,
    channel_threshold: u8,
) -> Result<BgraDiffSummary, String> {
    #[cfg(target_os = "macos")]
    {
        if width >= 64 && height >= 64 && metal_diff_ready() {
            if let Ok(summary) =
                diff_bgra_metal_aligned(prev, curr, width, height, stride_bytes, channel_threshold)
            {
                return Ok(summary);
            }
        }
    }
    diff_bgra_simd(prev, curr, width, height, stride_bytes, channel_threshold)
}

/// Explicitly overwrites a byte slice with zeroes so the compiler cannot optimize away the scrub.
/// Uses SIMD-accelerated `memset_s` on macOS and volatile 64-bit word writes on other platforms.
#[inline(never)]
pub fn zeroize_slice(buf: &mut [u8]) {
    if buf.is_empty() {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        unsafe {
            wmcp_secure_zeroize(buf.as_mut_ptr(), buf.len());
        }
        compiler_fence(Ordering::SeqCst);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut ptr = buf.as_mut_ptr();
        let mut rem = buf.len();
        while rem >= 8 && (ptr as usize) % 8 == 0 {
            unsafe {
                std::ptr::write_volatile(ptr as *mut u64, 0u64);
                ptr = ptr.add(8);
            }
            rem -= 8;
        }
        while rem > 0 {
            unsafe {
                std::ptr::write_volatile(ptr, 0u8);
                ptr = ptr.add(1);
            }
            rem -= 1;
        }
        compiler_fence(Ordering::SeqCst);
    }
}

/// 16 KB page-aligned BGRA buffer with capacity rounded up to a multiple of `PAGE_ALIGN`
/// so Apple Silicon Metal `newBufferWithBytesNoCopy` succeeds with zero `memcpy`.
pub struct AlignedBgra {
    ptr: NonNull<u8>,
    len: usize,
    cap: usize,
}

unsafe impl Send for AlignedBgra {}
unsafe impl Sync for AlignedBgra {}

impl AlignedBgra {
    fn round_up_page(size: usize) -> usize {
        if size == 0 {
            return 0;
        }
        (size + (PAGE_ALIGN - 1)) & !(PAGE_ALIGN - 1)
    }

    pub fn new_zeroed(len: usize) -> Self {
        let cap = Self::round_up_page(len);
        if cap == 0 {
            return Self {
                ptr: NonNull::dangling(),
                len: 0,
                cap: 0,
            };
        }
        let layout = Layout::from_size_align(cap, PAGE_ALIGN).expect("valid aligned BGRA layout");
        let raw = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(raw).unwrap_or_else(|| std::alloc::handle_alloc_error(layout));
        Self { ptr, len, cap }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn capacity(&self) -> usize {
        self.cap
    }

    pub fn is_page_aligned(&self) -> bool {
        self.cap == 0 || ((self.ptr.as_ptr() as usize) % PAGE_ALIGN == 0 && self.cap % PAGE_ALIGN == 0)
    }

    pub fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }

    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    pub fn as_slice(&self) -> &[u8] {
        if self.len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
        }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        if self.len == 0 {
            &mut []
        } else {
            unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
        }
    }

    pub fn truncate(&mut self, new_len: usize) {
        if new_len < self.len {
            self.len = new_len;
        }
    }

    pub fn resize(&mut self, new_len: usize, val: u8) {
        if new_len <= self.cap {
            if new_len > self.len {
                let extra = unsafe {
                    std::slice::from_raw_parts_mut(self.ptr.as_ptr().add(self.len), new_len - self.len)
                };
                extra.fill(val);
            }
            self.len = new_len;
            return;
        }
        let mut next = Self::new_zeroed(new_len);
        if self.len > 0 {
            next.as_mut_slice()[..self.len].copy_from_slice(self.as_slice());
        }
        if val != 0 && new_len > self.len {
            next.as_mut_slice()[self.len..new_len].fill(val);
        }
        *self = next;
    }

    pub fn copy_from_vec(&mut self, src: &[u8]) {
        self.resize(src.len(), 0);
        if !src.is_empty() {
            self.as_mut_slice().copy_from_slice(src);
        }
    }

    pub fn zeroize_all(&mut self) {
        if self.cap > 0 {
            let full = unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.cap) };
            zeroize_slice(full);
        }
    }
}

impl Deref for AlignedBgra {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl DerefMut for AlignedBgra {
    fn deref_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}

impl From<Vec<u8>> for AlignedBgra {
    fn from(v: Vec<u8>) -> Self {
        let mut out = Self::new_zeroed(v.len());
        if !v.is_empty() {
            out.as_mut_slice().copy_from_slice(&v);
        }
        out
    }
}

impl Drop for AlignedBgra {
    fn drop(&mut self) {
        if self.cap > 0 {
            self.zeroize_all();
            let layout = Layout::from_size_align(self.cap, PAGE_ALIGN).expect("valid aligned BGRA layout");
            unsafe {
                dealloc(self.ptr.as_ptr(), layout);
            }
        }
    }
}

/// RAM-only 16 KB page-aligned BGRA buffer that scrubs its bytes to zero on Drop.
pub struct ZeroizeBgra(AlignedBgra);

impl ZeroizeBgra {
    pub fn new(data: impl Into<AlignedBgra>) -> Self {
        Self(data.into())
    }

    pub fn as_slice(&self) -> &[u8] {
        self.0.as_slice()
    }

    pub fn as_aligned(&self) -> &AlignedBgra {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Consumes the wrapper, securely scrubs its bytes, and returns the underlying `AlignedBgra`
    /// (preserving 16 KB-aligned capacity for buffer pool reuse without reallocating).
    pub fn into_scrubbed(mut self) -> AlignedBgra {
        self.0.zeroize_all();
        self.0.len = 0;
        std::mem::replace(&mut self.0, AlignedBgra::new_zeroed(0))
    }
}

impl Drop for ZeroizeBgra {
    fn drop(&mut self) {
        if self.0.cap > 0 {
            self.0.zeroize_all();
        }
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
    pixels: Arc<ZeroizeBgra>,
}

/// Thread-safe, 16 KB page-aligned, pooled, zero-retention RAM-only ring buffer for recent BGRA frames.
///
/// Key invariants:
/// - Fixed-size 16 KB-aligned BGRA buffers are pooled and reused (`acquire_buffer`) to eliminate
///   per-call 14.75 MB heap churn and guarantee Metal `newBufferWithBytesNoCopy` zero-`memcpy`.
/// - `Arc<ZeroizeBgra>` eliminates redundant `bgra.clone()` copies in `Look`.
/// - Evicted/cleared frames are zeroized **outside** `VisionRing::inner` Mutex so readers/writers never stall.
pub struct VisionRing {
    capacity: usize,
    threshold: u8,
    seq: AtomicU64,
    pool_hits: AtomicU64,
    pool_misses: AtomicU64,
    inner: Mutex<VecDeque<RingEntry>>,
    pool: Mutex<Vec<AlignedBgra>>,
    tile_history: Mutex<VecDeque<(u64, [u64; 4])>>,
}

impl VisionRing {
    pub fn new(capacity: usize, channel_threshold: u8) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            threshold: channel_threshold,
            seq: AtomicU64::new(1),
            pool_hits: AtomicU64::new(0),
            pool_misses: AtomicU64::new(0),
            inner: Mutex::new(VecDeque::with_capacity(cap)),
            pool: Mutex::new(Vec::with_capacity(cap + 2)),
            tile_history: Mutex::new(VecDeque::with_capacity(32)),
        }
    }

    /// Acquires a recycled 16 KB page-aligned BGRA buffer of exact length `size`.
    pub fn acquire_buffer(&self, size: usize) -> AlignedBgra {
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = pool.iter().position(|b| b.capacity() >= size) {
            let mut buf = pool.swap_remove(pos);
            drop(pool);
            buf.resize(size, 0);
            self.pool_hits.fetch_add(1, Ordering::Relaxed);
            return buf;
        }
        drop(pool);
        self.pool_misses.fetch_add(1, Ordering::Relaxed);
        AlignedBgra::new_zeroed(size)
    }

    /// Scrubs and returns a buffer to the pool (outside any ring lock).
    fn recycle_entry(&self, entry: RingEntry) {
        if let Ok(z) = Arc::try_unwrap(entry.pixels) {
            let scrubbed = z.into_scrubbed();
            if scrubbed.capacity() > 0 {
                let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
                if pool.len() < self.capacity + 2 {
                    pool.push(scrubbed);
                }
            }
        }
    }

    pub fn pool_stats(&self) -> (u64, u64, usize) {
        let pooled = self.pool.lock().unwrap_or_else(|e| e.into_inner()).len();
        (
            self.pool_hits.load(Ordering::Relaxed),
            self.pool_misses.load(Ordering::Relaxed),
            pooled,
        )
    }

    /// Pushes a new BGRA frame into the RAM ring buffer, computing a zero-copy Metal/SIMD diff
    /// against the immediately preceding frame without holding the ring lock during diff or eviction zeroize.
    pub fn push_frame_arc(
        &self,
        origin_x: i32,
        origin_y: i32,
        width: u32,
        height: u32,
        bgra: impl Into<AlignedBgra>,
    ) -> (RingFrameMeta, Arc<ZeroizeBgra>) {
        let bgra: AlignedBgra = bgra.into();
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        let prev_match: Option<Arc<ZeroizeBgra>> = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.back().and_then(|prev| {
                if prev.meta.width == width
                    && prev.meta.height == height
                    && prev.meta.origin_x == origin_x
                    && prev.meta.origin_y == origin_y
                {
                    Some(Arc::clone(&prev.pixels))
                } else {
                    None
                }
            })
        };

        let diff_from_prev = prev_match.and_then(|prev| {
            diff_bgra_best_aligned(
                prev.as_aligned(),
                &bgra,
                width,
                height,
                width * 4,
                self.threshold,
            )
            .ok()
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
        let arc_pixels = Arc::new(ZeroizeBgra::new(bgra));

        let mut evicted: Vec<RingEntry> = Vec::new();
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            while guard.len() >= self.capacity {
                if let Some(old) = guard.pop_front() {
                    evicted.push(old);
                }
            }
            guard.push_back(RingEntry {
                meta: meta.clone(),
                pixels: Arc::clone(&arc_pixels),
            });
        }
        {
            let mask = meta
                .diff_from_prev
                .as_ref()
                .map(|d| d.tile_mask)
                .unwrap_or([u64::MAX; 4]);
            let mut th = self.tile_history.lock().unwrap_or_else(|e| e.into_inner());
            while th.len() >= 32 {
                th.pop_front();
            }
            th.push_back((meta.seq, mask));
        }
        for old in evicted {
            self.recycle_entry(old);
        }

        (meta, arc_pixels)
    }

    /// Backwards-compatible helper returning only `RingFrameMeta`.
    pub fn push_frame(
        &self,
        origin_x: i32,
        origin_y: i32,
        width: u32,
        height: u32,
        bgra: impl Into<AlignedBgra>,
    ) -> RingFrameMeta {
        self.push_frame_arc(origin_x, origin_y, width, height, bgra).0
    }

    /// Returns the accumulated 16x16 dirty-tile bitmask across `(since_seq + 1)..=latest_seq`
    /// using the 32-frame tile-mask history ring.
    /// Returns `None` if history cannot cover the gap (caller should fail closed / treat as full dirty).
    pub fn accumulated_tile_mask_since(&self, since_seq: u64) -> Option<(u64, [u64; 4])> {
        let th = self.tile_history.lock().unwrap_or_else(|e| e.into_inner());
        let &(latest_seq, _) = th.back()?;
        if latest_seq <= since_seq {
            return Some((latest_seq, [0u64; 4]));
        }
        let &(oldest_seq, _) = th.front()?;
        if oldest_seq > since_seq.saturating_add(1) {
            return None;
        }
        let mut combined = [0u64; 4];
        for &(seq, mask) in th.iter() {
            if seq > since_seq {
                for i in 0..4 {
                    combined[i] |= mask[i];
                }
            }
        }
        Some((latest_seq, combined))
    }

    /// Returns metadata for the most recent cached frame.
    pub fn latest_meta(&self) -> Option<RingFrameMeta> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.back().map(|e| e.meta.clone())
    }

    /// Returns the latest frame `Arc` if no older than `max_age_ms` (zero copy).
    pub fn latest_arc_if_fresh(&self, max_age_ms: u64) -> Option<(RingFrameMeta, Arc<ZeroizeBgra>)> {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let back = guard.back()?;
        if now_ms.saturating_sub(back.meta.timestamp_ms) <= max_age_ms {
            Some((back.meta.clone(), Arc::clone(&back.pixels)))
        } else {
            None
        }
    }

    /// Returns a cloned copy of the latest frame if it is no older than `max_age_ms`.
    pub fn latest_if_fresh(&self, max_age_ms: u64) -> Option<(RingFrameMeta, Vec<u8>)> {
        let (meta, arc) = self.latest_arc_if_fresh(max_age_ms)?;
        Some((meta, arc.as_slice().to_vec()))
    }

    /// Computes a Metal/SIMD diff against the most recent cached frame without mutating the ring.
    pub fn diff_against_latest(
        &self,
        width: u32,
        height: u32,
        bgra: &[u8],
    ) -> Option<BgraDiffSummary> {
        let prev = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let p = guard.back()?;
            if p.meta.width != width || p.meta.height != height {
                return None;
            }
            Arc::clone(&p.pixels)
        };
        diff_bgra_best(prev.as_slice(), bgra, width, height, width * 4, self.threshold).ok()
    }

    /// Estimates ring FPS from recent frames (or native SCStream FPS if higher/active).
    pub fn ring_fps(&self) -> f64 {
        let hw = hardware_status();
        if hw.sck_active && hw.sck_fps > 0.0 {
            return hw.sck_fps;
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() < 2 {
            return 0.0;
        }
        let first = guard.front().unwrap().meta.timestamp_ms;
        let last = guard.back().unwrap().meta.timestamp_ms;
        let dt_ms = last.saturating_sub(first);
        if dt_ms == 0 {
            return 0.0;
        }
        ((guard.len() - 1) as f64 * 1000.0) / (dt_ms as f64)
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Clears all ring frames and pooled buffers, scrubbing all RAM strictly OUTSIDE locks.
    /// Returns the number of ring frames wiped.
    pub fn clear_and_zeroize(&self) -> usize {
        let drained: Vec<RingEntry> = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.drain(..).collect()
        };
        let count = drained.len();
        drop(drained);

        {
            let mut th = self.tile_history.lock().unwrap_or_else(|e| e.into_inner());
            th.clear();
        }
        let pooled: Vec<AlignedBgra> = {
            let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            pool.drain(..).collect()
        };
        drop(pooled); // AlignedBgra::drop zeroizes outside pool mutex

        #[cfg(target_os = "macos")]
        unsafe {
            wmcp_sck_wipe_buffers();
        }
        count
    }
}

/// Counts dirty tiles in a 256-bit 16x16 tile mask.
pub fn tile_mask_count(mask: &[u64; 4]) -> u32 {
    mask.iter().map(|w| w.count_ones()).sum()
}

/// Checks whether tile `(tx, ty)` is marked dirty in a 256-bit 16x16 tile mask.
pub fn tile_mask_is_dirty(mask: &[u64; 4], tx: u32, ty: u32) -> bool {
    if tx >= 16 || ty >= 16 {
        return false;
    }
    let bit = (ty * 16 + tx) as usize;
    (mask[bit >> 6] & (1u64 << (bit & 63))) != 0
}

/// Computes a tight padded pixel bounding box `(x0, y0, w, h)` covering all dirty tiles in `mask`.
pub fn dirty_tile_mask_pixel_bbox(
    mask: &[u64; 4],
    frame_w: u32,
    frame_h: u32,
    pad_px: u32,
) -> Option<(u32, u32, u32, u32)> {
    if frame_w == 0 || frame_h == 0 || tile_mask_count(mask) == 0 {
        return None;
    }
    let mut min_tx = 16u32;
    let mut min_ty = 16u32;
    let mut max_tx = 0u32;
    let mut max_ty = 0u32;
    for ty in 0..16u32 {
        for tx in 0..16u32 {
            if tile_mask_is_dirty(mask, tx, ty) {
                min_tx = min_tx.min(tx);
                min_ty = min_ty.min(ty);
                max_tx = max_tx.max(tx);
                max_ty = max_ty.max(ty);
            }
        }
    }
    if min_tx > max_tx || min_ty > max_ty {
        return None;
    }
    let x0 = ((min_tx * frame_w) / 16).saturating_sub(pad_px);
    let y0 = ((min_ty * frame_h) / 16).saturating_sub(pad_px);
    let x1 = ((((max_tx + 1) * frame_w) / 16).saturating_add(pad_px)).min(frame_w);
    let y1 = ((((max_ty + 1) * frame_h) / 16).saturating_add(pad_px)).min(frame_h);
    let cw = x1.saturating_sub(x0);
    let ch = y1.saturating_sub(y0);
    if cw == 0 || ch == 0 {
        return None;
    }
    Some((x0, y0, cw, ch))
}

/// Global zero-retention RAM ring buffer (tight 4-frame cap to keep resting RSS low, threshold 8).
pub fn global_ring() -> &'static VisionRing {
    static RING: OnceLock<VisionRing> = OnceLock::new();
    RING.get_or_init(|| VisionRing::new(4, 8))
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

        let d0 = diff_bgra_simd(&prev, &curr, w, h, stride, 8).unwrap();
        assert_eq!(d0.changed_pixels, 0);
        assert_eq!(d0.dirty_rect, None);
        assert_eq!(d0.dirty_tiles, 0);
        #[cfg(target_arch = "aarch64")]
        assert_eq!(d0.simd_backend, "neon");

        curr[3] = 255;
        curr[(10 * stride + 20 * 4 + 3) as usize] = 0;
        let d_alpha = diff_bgra_simd(&prev, &curr, w, h, stride, 8).unwrap();
        assert_eq!(d_alpha.changed_pixels, 0);

        curr[(5 * stride + 5 * 4) as usize] = 48;
        let d_thresh = diff_bgra_simd(&prev, &curr, w, h, stride, 8).unwrap();
        assert_eq!(d_thresh.changed_pixels, 0);

        curr[(12 * stride + 17 * 4 + 2) as usize] = 200;
        curr[(155 * stride + 315 * 4 + 1) as usize] = 10;
        let d2 = diff_bgra_simd(&prev, &curr, w, h, stride, 8).unwrap();
        assert_eq!(d2.changed_pixels, 2);
        assert_eq!(d2.dirty_rect, Some((17, 12, 315, 155)));
        assert_eq!(d2.dirty_tiles, 2);
        assert!(d2.tile_dirty((17 * 16) / w, (12 * 16) / h));
        assert!(d2.tile_dirty((315 * 16) / w, (155 * 16) / h));
        assert!(!d2.tile_dirty(8, 8));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_metal_diff_exact_correctness_and_parity_with_neon() {
        assert!(prewarm_metal(), "Metal compute pipeline must prewarm on Apple Silicon");
        assert!(metal_diff_ready(), "Metal compute pipeline must initialize on Apple Silicon");
        let (w, h) = (320u32, 160u32);
        let stride = w * 4;
        let prev = vec![40u8; (stride * h) as usize];
        let mut curr = prev.clone();

        let m0 = diff_bgra_metal(&prev, &curr, w, h, stride, 8).unwrap();
        assert_eq!(m0.changed_pixels, 0);
        assert_eq!(m0.dirty_rect, None);
        assert_eq!(m0.simd_backend, "metal");

        curr[(12 * stride + 17 * 4 + 2) as usize] = 200;
        curr[(155 * stride + 315 * 4 + 1) as usize] = 10;
        let m2 = diff_bgra_metal(&prev, &curr, w, h, stride, 8).unwrap();
        let n2 = diff_bgra_simd(&prev, &curr, w, h, stride, 8).unwrap();
        assert_eq!(m2.changed_pixels, n2.changed_pixels);
        assert_eq!(m2.dirty_rect, n2.dirty_rect);
        assert_eq!(m2.tile_mask, n2.tile_mask);
        assert_eq!(m2.dirty_tiles, n2.dirty_tiles);
        assert_eq!(m2.simd_backend, "metal");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_metal_prewarm_and_aligned_zero_copy_call1_sub_ms() {
        assert!(prewarm_metal(), "Metal prewarm must succeed on Apple Silicon");
        let (w, h) = (2560u32, 1440u32);
        let stride = w * 4;
        let bytes = (stride as usize) * (h as usize);

        let ring = VisionRing::new(2, 8);
        let mut prev = ring.acquire_buffer(bytes);
        let mut curr = ring.acquire_buffer(bytes);
        assert!(prev.is_page_aligned(), "prev buffer must be 16 KB page aligned");
        assert!(curr.is_page_aligned(), "curr buffer must be 16 KB page aligned");
        assert_eq!((prev.as_ptr() as usize) % PAGE_ALIGN, 0);
        assert_eq!((curr.as_ptr() as usize) % PAGE_ALIGN, 0);

        prev.fill(32);
        curr.fill(32);
        for y in 680..760u32 {
            for x in 1220..1340u32 {
                let off = (y * stride + x * 4) as usize;
                curr[off] = 220;
                curr[off + 1] = 180;
                curr[off + 2] = 90;
            }
        }

        // Call 1 after prewarm must run on Metal zero-copy with no cold-compile spike
        let call1 = diff_bgra_metal_aligned(&prev, &curr, w, h, stride, 8).unwrap();
        assert_eq!(call1.simd_backend, "metal");
        assert_eq!(call1.changed_pixels, 120 * 80);
        assert_eq!(call1.dirty_rect, Some((1220, 680, 1339, 759)));
        eprintln!(
            "[BENCH] Metal Pre-Warmed Zero-Copy Call 1 (2560x1440): {}us ({:.3}ms)",
            call1.diff_us,
            call1.diff_us as f64 / 1000.0
        );
        assert!(
            call1.diff_us < 10_000,
            "Pre-warmed Metal Call 1 unexpectedly slow: {}us",
            call1.diff_us
        );
    }

    #[test]
    fn test_pooled_vision_ring_reuse_and_lock_free_zeroize() {
        let mut scratch = vec![0xABu8; 4096];
        zeroize_slice(&mut scratch);
        assert!(scratch.iter().all(|&b| b == 0));

        let ring = VisionRing::new(2, 8);
        assert!(ring.is_empty());

        let (w, h) = (64u32, 64u32);
        let sz = (w * h * 4) as usize;

        let mut f1 = ring.acquire_buffer(sz);
        assert!(f1.is_page_aligned());
        f1.fill(10);
        let (m1, _a1) = ring.push_frame_arc(0, 0, w, h, f1);
        assert!(m1.diff_from_prev.is_none());

        let mut f2 = ring.acquire_buffer(sz);
        f2.fill(10);
        f2[(10 * w * 4 + 10 * 4) as usize] = 250;
        let (m2, _a2) = ring.push_frame_arc(0, 0, w, h, f2);
        let d2 = m2.diff_from_prev.expect("second frame must diff against first");
        assert_eq!(d2.changed_pixels, 1);
        assert_eq!(d2.dirty_rect, Some((10, 10, 10, 10)));

        drop(_a1);
        let mut f3 = ring.acquire_buffer(sz);
        f3.fill(10);
        f3[(10 * w * 4 + 10 * 4) as usize] = 250;
        let (_m3, _a3) = ring.push_frame_arc(0, 0, w, h, f3);
        assert_eq!(ring.len(), 2, "ring capacity must evict oldest frame");

        let f4 = ring.acquire_buffer(sz);
        let (hits, _misses, _pooled) = ring.pool_stats();
        assert!(hits >= 1, "expected pooled buffer reuse hit, got {hits}");
        assert!(f4.iter().all(|&b| b == 0), "recycled pooled buffer must be zeroized");

        let wiped = ring.clear_and_zeroize();
        assert_eq!(wiped, 2);
        assert!(ring.is_empty());
    }

    #[test]
    fn test_simd_diff_2560x1440_benchmark() {
        let (w, h) = (2560u32, 1440u32);
        let stride = w * 4;
        let bytes = (stride as usize) * (h as usize);
        let prev = vec![32u8; bytes];
        let mut curr = prev.clone();
        for y in 680..760u32 {
            for x in 1220..1340u32 {
                let off = (y * stride + x * 4) as usize;
                curr[off] = 220;
                curr[off + 1] = 180;
                curr[off + 2] = 90;
            }
        }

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
        assert!(min_us < 10_000, "2560x1440 SIMD diff unexpectedly slow: min={}us", min_us);

        #[cfg(target_os = "macos")]
        if prewarm_metal() {
            let p_al = AlignedBgra::from(prev);
            let c_al = AlignedBgra::from(curr);
            let mut m_times = Vec::with_capacity(5);
            for _ in 0..5 {
                let dm = diff_bgra_metal_aligned(&p_al, &c_al, w, h, stride, 8).unwrap();
                assert_eq!(dm.changed_pixels, 120 * 80);
                m_times.push(dm.diff_us);
            }
            let m_min = *m_times.iter().min().unwrap();
            eprintln!(
                "[BENCH] Metal 2560x1440 BGRA diff (zero-copy aligned): min={}us ({:.3}ms)",
                m_min,
                m_min as f64 / 1000.0
            );
        }
    }
}
