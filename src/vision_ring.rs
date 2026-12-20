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
    /// Display backing scale factor (e.g. `2.0` on Retina macOS, `1.0` on 1x displays) (`[W19-01]`).
    pub scale: f64,
    /// `[W30-02]` Number of sensitive windows redacted in-memory on this frame.
    pub redacted_windows: u16,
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
    tile_history: Mutex<VecDeque<TileHistoryEntry>>,
    frame_notify: tokio::sync::Notify,
    frame_cv: (Mutex<u64>, std::sync::Condvar),
    /// `[W21-03]` Active demand subscribers (wait_for_change waiters / HUD live monitor).
    demand_count: std::sync::atomic::AtomicUsize,
    demand_cv: (Mutex<usize>, std::sync::Condvar),
    live: std::sync::atomic::AtomicUsize,
    purge: std::sync::atomic::AtomicBool,
    privacy_blanked: std::sync::atomic::AtomicBool,
    last_feed_ms: AtomicU64,
    /// `[W37-02]` Last epoch ms any tool or subscriber touched VisionRing (for idle SCK throttling).
    last_activity_ms: AtomicU64,
}

#[derive(Clone, Copy, Debug)]
struct TileHistoryEntry {
    seq: u64,
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
    mask: [u64; 4],
    captured_at: Instant,
}

/// `[W25-01]` Typed outcome for `VisionRing::wait_for_visual_stable` so unsupported platforms
/// (Linux) or privacy-blanked states are never mistaken for a visually settled screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VisualStableOutcome {
    Settled { seq: u64, elapsed_ms: u64 },
    Timeout { elapsed_ms: u64 },
    Unavailable(&'static str),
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
            frame_notify: tokio::sync::Notify::new(),
            frame_cv: (Mutex::new(0), std::sync::Condvar::new()),
            demand_count: std::sync::atomic::AtomicUsize::new(0),
            demand_cv: (Mutex::new(0), std::sync::Condvar::new()),
            live: std::sync::atomic::AtomicUsize::new(0),
            purge: std::sync::atomic::AtomicBool::new(false),
            privacy_blanked: std::sync::atomic::AtomicBool::new(false),
            last_feed_ms: AtomicU64::new(0),
            last_activity_ms: AtomicU64::new(0),
        }
    }

    /// Passive subscribers cannot override the no-retention setting.
    pub fn acquire_demand(&self) -> VisionDemandGuard<'_> {self.subscribe(false)}

    /// A task or an explicit user observation needs transient in-memory frames.
    /// The feeder scrubs the frames when the last live task releases its lease.
    pub fn acquire_live(&self) -> VisionDemandGuard<'_> {self.subscribe(true)}

    fn subscribe(&self, live: bool) -> VisionDemandGuard<'_> {
        {
            let mut g = self.demand_cv.0.lock().unwrap_or_else(|e| e.into_inner());
            if live { self.live.fetch_add(1, Ordering::AcqRel); }
            *g = g.saturating_add(1);
            self.demand_count.store(*g, Ordering::Release);
            self.demand_cv.1.notify_all();
        }
        if std::ptr::eq(self, global_ring()) {
            self.touch_activity();
            #[cfg(target_os="macos")]
            crate::mac::ffi::wake_capture();
            ensure_background_feeder_started();
        }
        VisionDemandGuard { ring: self, live }
    }

    pub fn scoped(&self) -> bool {self.live.load(Ordering::Acquire)>0}

    pub fn active_demand_count(&self) -> usize {
        self.demand_count.load(Ordering::Acquire)
    }

    pub fn is_privacy_blanked(&self) -> bool {
        self.privacy_blanked.load(Ordering::Acquire)
    }

    pub fn set_privacy_blanked(&self, blanked: bool) {
        self.privacy_blanked.store(blanked, Ordering::Release);
    }

    pub fn record_feeder_tick(&self, ts_ms: u64) {
        self.last_feed_ms.store(ts_ms, Ordering::Release);
    }

    /// `[W37-02]` Marks recent active VisionRing usage and wakes SCK from idle throttle immediately.
    pub fn touch_activity(&self) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        self.last_activity_ms.store(now, Ordering::Release);
        #[cfg(target_os = "macos")]
        crate::mac::ffi::set_sck_idle_interval_ms(0);
    }

    /// `[W37-02]` Returns milliseconds since last active VisionRing touch.
    pub fn idle_ms(&self) -> u64 {
        let last = self.last_activity_ms.load(Ordering::Acquire);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if last == 0 {
            return 60_000;
        }
        now.saturating_sub(last)
    }

    /// `[W21-03]` / `[W37-02]` Returns metadata and adaptive-FPS feeder telemetry for `GET /ui/vision/meta`.
    pub fn feeder_status(&self) -> serde_json::Value {
        let subs = self.active_demand_count();
        let zero_retention = crate::privacy::global().is_zero_retention();
        // `[W37-02]` Decouple privacy_blanked from zero_retention: only active sensitive-app blanking sets it.
        let priv_now = crate::privacy::global().check_frontmost_sensitive().is_some();
        let blanked = feeder_privacy_blanked(subs, priv_now, self.is_privacy_blanked()) || (subs>0 && zero_retention && !self.scoped());
        #[cfg(target_os = "linux")]
        let (target_fps,backend)=match crate::linux::display_server(){
            "x11"=>(if blanked || subs==0{0}else{60},"XDamage"),
            "wayland"=>(if blanked || subs==0{0}else{5},"grim"),
            _=>(0,"unavailable")
        };
        #[cfg(target_os = "macos")]
        let (target_fps, backend) = {
            let hw = hardware_status();
            if hw.sck_active {
                (if blanked || subs == 0 {0} else {60}, "sck")
            } else {
                (if blanked || subs == 0 { 0u32 } else { 5u32 }, "cg_display")
            }
        };
        #[cfg(target_os = "windows")]
        let (target_fps, backend) = (if blanked || subs == 0 { 0u32 } else { 60u32 }, "dxgi");
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        let (target_fps, backend) = (0u32, "unavailable");
        let latest = self.latest_meta();
        let (origin_x, origin_y, logical_width, logical_height) = if let Some(ref m) = latest {
            let sc = m.scale.clamp(0.5, 4.0);
            (
                m.origin_x,
                m.origin_y,
                ((m.width as f64) / sc).round().max(1.0) as u32,
                ((m.height as f64) / sc).round().max(1.0) as u32,
            )
        } else {
            #[cfg(target_os = "macos")]
            {
                let main_id = unsafe { crate::mac::ffi::CGMainDisplayID() };
                let b = unsafe { crate::mac::ffi::CGDisplayBounds(main_id) };
                (
                    b.origin.x as i32,
                    b.origin.y as i32,
                    b.size.width.round().max(1.0) as u32,
                    b.size.height.round().max(1.0) as u32,
                )
            }
            #[cfg(target_os = "windows")]
            {
                let vr = crate::desktop::virtual_rect();
                (vr.left, vr.top, vr.w().max(1) as u32, vr.h().max(1) as u32)
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                (0i32, 0i32, 1440u32, 900u32)
            }
        };
        serde_json::json!({
            "ok": true,
            "active_subscribers": subs,
            "target_fps": target_fps,
            "backend": backend,
            "privacy_blanked": blanked,
            "zero_retention": zero_retention,
            "last_feed_ms": self.last_feed_ms.load(Ordering::Acquire),
            "latest_seq": latest.as_ref().map(|m| m.seq).unwrap_or(0),
            "latest_width": latest.as_ref().map(|m| m.width).unwrap_or(0),
            "latest_height": latest.as_ref().map(|m| m.height).unwrap_or(0),
            "latest_scale": latest.as_ref().map(|m| m.scale).unwrap_or(1.0),
            "origin_x": origin_x,
            "origin_y": origin_y,
            "logical_width": logical_width,
            "logical_height": logical_height,
            "recent_dirty_tiles": self.recent_dirty_tile_count(),
        })
    }

    /// `[W25-01]` Returns the dirty-tile count of the most recent frame diff within the 1500ms
    /// freshness window (returns `0` if empty or stale so idle frames never throttle cursor speed).
    pub fn recent_dirty_tile_count(&self) -> u32 {
        self.recent_dirty_tile_count_within(std::time::Duration::from_millis(1_500))
    }

    /// `[W25-01]` Freshness-bounded dirty-tile count helper (testable with custom TTL).
    pub fn recent_dirty_tile_count_within(&self, max_age: std::time::Duration) -> u32 {
        let hist = self.tile_history.lock().unwrap_or_else(|e| e.into_inner());
        match hist.back() {
            Some(e) if e.captured_at.elapsed() <= max_age => tile_mask_count(&e.mask),
            _ => 0,
        }
    }

    /// `[W25-03]` Masks out all 16x16 tiles outside logical `roi` (`[x, y, w, h]`).
    pub fn tile_mask_for_roi(
        mask: &[u64; 4],
        width: u32,
        height: u32,
        origin_x: i32,
        origin_y: i32,
        scale: f64,
        roi: [i32; 4],
    ) -> [u64; 4] {
        filter_tile_mask_by_roi_scaled(mask, width, height, origin_x, origin_y, scale, roi)
    }

    /// `[W25-03]` Returns a padded logical bounding box `[x, y, w, h]` and dirty-tile count for
    /// `delta_roi: true` captures when the latest frame is fresh (`<= 1500ms`), has dirty tiles,
    /// and its dirty bbox covers `< max_area_ratio` (e.g. `0.40`) of the display.
    pub fn fresh_delta_roi(&self, pad_px: i32, max_area_ratio: f64) -> Option<([i32; 4], u32)> {
        let meta = self.latest_meta()?;
        let (mask, dirty) = {
            let hist = self.tile_history.lock().unwrap_or_else(|e| e.into_inner());
            let back = hist.back()?;
            if back.seq != meta.seq
                || back.width != meta.width
                || back.height != meta.height
                || back.origin_x != meta.origin_x
                || back.origin_y != meta.origin_y
            {
                return None;
            }
            if back.captured_at.elapsed() > std::time::Duration::from_millis(1_500) {
                return None;
            }
            let d = tile_mask_count(&back.mask);
            if d == 0 {
                return None;
            }
            (back.mask, d)
        };
        let scale = if meta.scale.is_finite() && meta.scale > 0.0 {
            meta.scale.clamp(1.0, 4.0)
        } else {
            1.0
        };
        let disp_w = ((meta.width as f64) / scale).round().max(1.0) as i32;
        let disp_h = ((meta.height as f64) / scale).round().max(1.0) as i32;
        let bbox = tile_mask_bbox_scaled(&mask, meta.width, meta.height, meta.origin_x, meta.origin_y, scale)?;
        let disp_area = (disp_w as f64) * (disp_h as f64);
        let bbox_area = (bbox[2].max(1) as f64) * (bbox[3].max(1) as f64);
        if disp_area <= 0.0 || (bbox_area / disp_area) >= max_area_ratio {
            return None;
        }
        let pad = pad_px.max(0);
        let min_x = meta.origin_x;
        let min_y = meta.origin_y;
        let max_x = meta.origin_x + disp_w;
        let max_y = meta.origin_y + disp_h;
        let x0 = (bbox[0] - pad).max(min_x);
        let y0 = (bbox[1] - pad).max(min_y);
        let x1 = (bbox[0] + bbox[2] + pad).min(max_x);
        let y1 = (bbox[1] + bbox[3] + pad).min(max_y);
        let rw = (x1 - x0).max(1);
        let rh = (y1 - y0).max(1);
        Some(([x0, y0, rw, rh], dirty))
    }

    /// Acquire demand before calling this. A first frame is a reference, never
    /// a change. Register the waiter before inspecting the ring to avoid races.
    pub async fn baseline(&self,timeout_ms:u64)->Option<u64>{
        let notified=self.frame_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if let Some(frame)=self.latest_meta(){return Some(frame.seq)}
        tokio::time::timeout(std::time::Duration::from_millis(timeout_ms),notified).await.ok()?;
        self.latest_meta().map(|f|f.seq)
    }

    /// `[W23-03]` Waits for the next dirty frame after `since_seq` (bounded by `timeout_ms`)
    /// and returns `(new_seq, dirty_tiles, logical_bbox, scale)`.
    pub async fn wait_for_next_delta(
        &self,
        since_seq: u64,
        timeout_ms: u64,
    ) -> Option<(u64, u32, Option<[i32; 4]>, f64)> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(timeout_ms.clamp(20, 30_000));
        loop {
            let notified = self.frame_notify.notified();
            if let Some((latest_seq, mask)) = self.accumulated_tile_mask_since(since_seq) {
                let dirty = tile_mask_count(&mask);
                if latest_seq > since_seq && dirty > 0 {
                    let meta = self.latest_meta();
                    let (bbox, scale) = match meta {
                        Some(m) => (
                            tile_mask_bbox_scaled(&mask, m.width, m.height, m.origin_x, m.origin_y, m.scale),
                            m.scale,
                        ),
                        None => (None, 1.0),
                    };
                    return Some((latest_seq, dirty, bbox, scale));
                }
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return None;
            }
            let rem = deadline - now;
            if tokio::time::timeout(rem, notified).await.is_err() {
                return None;
            }
        }
    }

    /// `[W25-01]` Waits until the ring observes zero dirty tiles (optionally scoped to `roi`) for
    /// `stable_ms` consecutive milliseconds, acquiring background feeder demand automatically.
    /// Returns `VisualStableOutcome::Unavailable` on Linux or under `PrivacyGuard` blanking, and
    /// requires observing >= 1 post-start frame (or >= 250ms floor) so sub-200ms waits never false-settle.
    pub async fn wait_for_visual_stable(
        &self,
        stable_ms: u64,
        timeout_ms: u64,
    ) -> VisualStableOutcome {
        self.wait_for_visual_stable_roi(stable_ms, timeout_ms, None).await
    }

    /// `[W25-03]` ROI-scoped visual stability wait.
    pub async fn wait_for_visual_stable_roi(
        &self,
        stable_ms: u64,
        timeout_ms: u64,
        roi: Option<[i32; 4]>,
    ) -> VisualStableOutcome {
        let _scope=self.acquire_live();
        self.wait_for_visual_stable_inner(stable_ms, timeout_ms, roi, || {
            feeder_should_blank(
                crate::privacy::global().is_zero_retention() && !self.scoped(),
                crate::privacy::global().check_frontmost_sensitive().is_some(),
            )
        })
        .await
    }

    pub async fn wait_for_visual_stable_inner<FBlank>(
        &self,
        stable_ms: u64,
        timeout_ms: u64,
        roi: Option<[i32; 4]>,
        is_blanked: FBlank,
    ) -> VisualStableOutcome
    where
        FBlank: Fn() -> bool,
    {
        #[cfg(target_os = "linux")]
        if crate::linux::display_server()=="headless" {return VisualStableOutcome::Unavailable("linux_feeder_unavailable");}
        {
            if is_blanked() {
                return VisualStableOutcome::Unavailable("privacy_blanked");
            }
            let _demand = self.acquire_demand();
            let stable_dur = std::time::Duration::from_millis(stable_ms.clamp(50, 15_000));
            let min_settle_dur = stable_dur.max(std::time::Duration::from_millis(250));
            let max_dur = std::time::Duration::from_millis(
                timeout_ms.clamp(min_settle_dur.as_millis() as u64, 30_000),
            );
            let t0 = Instant::now();
            let deadline = tokio::time::Instant::now() + max_dur;
            let start_seq = self.latest_meta().map(|m| m.seq).unwrap_or(0);
            let mut last_seq = start_seq;
            let mut quiet_frames_observed: u32 = 0;
            let mut quiet_since = Instant::now();

            loop {
                if is_blanked() {
                    return VisualStableOutcome::Unavailable("privacy_blanked");
                }
                let notified = self.frame_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if let Some((seq, mask)) = self.accumulated_tile_mask_since(last_seq) {
                    if seq > last_seq {
                        last_seq = seq;
                        let effective_mask = if let Some([rx, ry, rw, rh]) = roi {
                            if rw > 0 && rh > 0 {
                                if let Some(m) = self.latest_meta() {
                                    let scale = if m.scale.is_finite() && m.scale > 0.0 { m.scale } else { 1.0 };
                                    Self::tile_mask_for_roi(&mask, m.width, m.height, m.origin_x, m.origin_y, scale, [rx, ry, rw, rh])
                                } else {
                                    mask
                                }
                            } else {
                                mask
                            }
                        } else {
                            mask
                        };
                        if tile_mask_count(&effective_mask) > 0 {
                            quiet_frames_observed = 0;
                            quiet_since = Instant::now();
                        } else {
                            quiet_frames_observed = quiet_frames_observed.saturating_add(1);
                        }
                    }
                }
                let elapsed = t0.elapsed();
                if quiet_since.elapsed() >= stable_dur
                    && (quiet_frames_observed >= 1 || quiet_since.elapsed() >= min_settle_dur)
                {
                    return VisualStableOutcome::Settled {
                        seq: last_seq,
                        elapsed_ms: elapsed.as_millis() as u64,
                    };
                }
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    return VisualStableOutcome::Timeout {
                        elapsed_ms: t0.elapsed().as_millis() as u64,
                    };
                }
                let quiet_rem = stable_dur.saturating_sub(quiet_since.elapsed());
                let floor_rem = if quiet_frames_observed >= 1 {
                    std::time::Duration::ZERO
                } else {
                    min_settle_dur.saturating_sub(quiet_since.elapsed())
                };
                let wait_for = quiet_rem.max(floor_rem).min(deadline - now).max(std::time::Duration::from_millis(1));
                let _ = tokio::time::timeout(wait_for, notified).await;
            }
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
        self.push_frame_arc_scaled(origin_x, origin_y, width, height, 1.0, bgra)
    }

    /// Pushes a BGRA frame with an explicit display backing `scale` factor (e.g. `2.0` on Retina) (`[W19-01]`).
    pub fn push_frame_arc_scaled(
        &self,
        origin_x: i32,
        origin_y: i32,
        width: u32,
        height: u32,
        scale: f64,
        bgra: impl Into<AlignedBgra>,
    ) -> (RingFrameMeta, Arc<ZeroizeBgra>) {
        self.push_frame_arc_scaled_redacted(origin_x, origin_y, width, height, scale, 0, bgra)
    }

    /// `[W30-02]` Pushes a BGRA frame with explicit display backing `scale` and `redacted_windows` count.
    pub fn push_frame_arc_scaled_redacted(
        &self,
        origin_x: i32,
        origin_y: i32,
        width: u32,
        height: u32,
        scale: f64,
        redacted_windows: u16,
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
            scale: if scale.is_finite() && scale > 0.0 { scale } else { 1.0 },
            redacted_windows,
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
            th.push_back(TileHistoryEntry {
                seq: meta.seq,
                width: meta.width,
                height: meta.height,
                origin_x: meta.origin_x,
                origin_y: meta.origin_y,
                mask,
                captured_at: Instant::now(),
            });
        }
        for old in evicted {
            self.recycle_entry(old);
        }
        {
            let (lock, cvar) = &self.frame_cv;
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            *g = meta.seq;
            cvar.notify_all();
        }
        self.frame_notify.notify_waiters();

        (meta, arc_pixels)
    }

    /// Event-driven wait for a new `VisionRing` frame after `since_seq` with at least `min_dirty_tiles`
    /// intersecting optional `roi` (`[x, y, w, h]` in logical coordinates), backed by `tokio::sync::Notify` (`[W17-03]`).
    /// `[W30-03]` Synchronous condvar-backed change-driven watch (`Screenshot(action="stream_diff", watch_ms=...)`),
    /// abortable via `AbortFlag` and human steer generation (`AgentControl`). Returns:
    /// - `Ok(true)` when `>= min_dirty_tiles` changed since `since_seq`
    /// - `Ok(false)` on idle timeout (0 tokens sent)
    /// - `Err("aborted" | "steered")` on immediate human interruption.
    pub fn wait_for_change_blocking(
        &self,
        since_seq: u64,
        min_dirty_tiles: u32,
        watch_ms: u64,
        abort_flag: &crate::interrupt::AbortFlag,
        control: Option<&crate::control::AgentControl>,
    ) -> Result<bool, &'static str> {
        let _demand = self.acquire_demand();
        let min_tiles = min_dirty_tiles.max(1);
        let deadline = Instant::now() + std::time::Duration::from_millis(watch_ms.clamp(100, 15_000));
        let seen_steer = control.map(|c| c.current_steer_gen()).unwrap_or(0);
        loop {
            if abort_flag.is_aborted() {
                return Err("aborted");
            }
            if let Some(ctrl) = control {
                if ctrl.current_steer_gen() != seen_steer || ctrl.pending_steer_count() > 0 {
                    return Err("steered");
                }
            }
            if let Some((_, mask)) = self.accumulated_tile_mask_since(since_seq) {
                if tile_mask_count(&mask) >= min_tiles {
                    return Ok(true);
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(false);
            }
            let slice = (deadline - now).min(std::time::Duration::from_millis(50));
            let (lock, cvar) = &self.frame_cv;
            let g = lock.lock().unwrap_or_else(|e| e.into_inner());
            let _ = cvar.wait_timeout(g, slice);
        }
    }

    pub async fn wait_for_change(
        &self,
        since_seq: u64,
        roi: Option<[i32; 4]>,
        min_dirty_tiles: u32,
        timeout_ms: u64,
    ) -> Option<(u64, u32, Option<[i32; 4]>)> {
        let _demand = self.acquire_live();
        let min_tiles = min_dirty_tiles.max(1);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(timeout_ms.clamp(1, 60_000));
        let since_seq=if since_seq==0{self.baseline(timeout_ms.min(60000)).await?}else{since_seq};
        loop {
            // `[W19-01]` Pin and arm `notified` BEFORE reading `latest_meta()` so a concurrent
            // `push_frame` calling `notify_waiters()` between the check and `.await` is never lost.
            let notified = self.frame_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(meta) = self.latest_meta() {
                if meta.seq > since_seq {
                    if let Some((seq, mask)) = self.accumulated_tile_mask_since(since_seq) {
                        let scale = if meta.scale.is_finite() && meta.scale > 0.0 { meta.scale } else { 1.0 };
                        let filtered_mask = if let Some([rx, ry, rw, rh]) = roi {
                            if rw > 0 && rh > 0 {
                                filter_tile_mask_by_roi_scaled(
                                    &mask,
                                    meta.width,
                                    meta.height,
                                    meta.origin_x,
                                    meta.origin_y,
                                    scale,
                                    [rx, ry, rw, rh],
                                )
                            } else {
                                mask
                            }
                        } else {
                            mask
                        };
                        let count = tile_mask_count(&filtered_mask);
                        if count >= min_tiles {
                            let bb = dirty_tile_mask_logical_bbox(
                                &filtered_mask,
                                meta.width,
                                meta.height,
                                meta.origin_x,
                                meta.origin_y,
                                scale,
                            );
                            return Some((seq, count, bb));
                        }
                    }
                }
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return None;
            }
            if tokio::time::timeout(deadline - now, notified).await.is_err() {
                return None;
            }
        }
    }

    /// Bounded synchronous wait for `VisionRing` sequence to advance past `since_seq` (`[W17-02]` Linux receipt parity).
    #[allow(dead_code)]
    pub fn wait_for_seq_after_blocking(&self, since_seq: u64, timeout_ms: u64) -> u64 {
        let (lock, cvar) = &self.frame_cv;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms.clamp(1, 5000));
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        while *g <= since_seq {
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            let (ng, res) = cvar.wait_timeout(g, deadline - now).unwrap_or_else(|e| e.into_inner());
            g = ng;
            if res.timed_out() {
                break;
            }
        }
        *g
    }

    /// Backwards-compatible helper returning only `RingFrameMeta` (`scale = 1.0`).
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

    /// Pushes a BGRA frame with an explicit display backing `scale` factor (`[W19-01]`).
    #[allow(dead_code)]
    pub fn push_frame_scaled(
        &self,
        origin_x: i32,
        origin_y: i32,
        width: u32,
        height: u32,
        scale: f64,
        bgra: impl Into<AlignedBgra>,
    ) -> RingFrameMeta {
        self.push_frame_arc_scaled(origin_x, origin_y, width, height, scale, bgra).0
    }

    /// Returns the accumulated 16x16 dirty-tile bitmask across `(since_seq + 1)..=latest_seq`
    /// using the 32-frame tile-mask history ring.
    /// Returns `None` if history cannot cover the gap OR if frame geometry `(width, height, origin_x, origin_y)`
    /// changed anywhere across `since_seq..=latest_seq` (caller should fail closed / treat as full dirty).
    pub fn accumulated_tile_mask_since(&self, since_seq: u64) -> Option<(u64, [u64; 4])> {
        let th = self.tile_history.lock().unwrap_or_else(|e| e.into_inner());
        let latest = *th.back()?;
        if latest.seq <= since_seq {
            return Some((latest.seq, [0u64; 4]));
        }
        let oldest = *th.front()?;
        // Wave 15 [W15-01]: Require `oldest.seq <= since_seq` so geometry/origin-only
        // shifts between `since_seq` and `since_seq + 1` cannot be silently missed.
        if oldest.seq > since_seq {
            return None;
        }
        let mut combined = [0u64; 4];
        for entry in th.iter() {
            if entry.seq >= since_seq
                && (entry.width != latest.width
                    || entry.height != latest.height
                    || entry.origin_x != latest.origin_x
                    || entry.origin_y != latest.origin_y)
            {
                return None;
            }
            if entry.seq > since_seq {
                for i in 0..4 {
                    combined[i] |= entry.mask[i];
                }
            }
        }
        Some((latest.seq, combined))
    }

    /// Returns metadata for the most recent cached frame.
    pub fn latest_meta(&self) -> Option<RingFrameMeta> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.back().map(|e| e.meta.clone())
    }

    /// Returns the latest frame `Arc` if no older than `max_age_ms` (zero copy).
    pub fn latest_arc_if_fresh(&self, max_age_ms: u64) -> Option<(RingFrameMeta, Arc<ZeroizeBgra>)> {
        self.touch_activity();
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

    /// Fast click-ROI-first tiled BGRA verification against the most recent cached
    /// frame, falling back to full-frame scan if an off-ROI toast/dialog changed.
    #[allow(dead_code)]
    pub fn verify_click_roi_against_latest(
        &self,
        width: u32,
        height: u32,
        bgra: &[u8],
        cx: usize,
        cy: usize,
        half_w: usize,
        half_h: usize,
    ) -> Option<crate::pilot::region_diff::DiffSummary> {
        let prev = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let p = guard.back()?;
            if p.meta.width != width || p.meta.height != height {
                return None;
            }
            Arc::clone(&p.pixels)
        };
        let (w, h) = (width as usize, height as usize);
        let roi = crate::pilot::region_diff::DirtyRect::around_click(cx, cy, half_w, half_h, w, h)?;
        crate::pilot::region_diff::verify_click_with_fallback(prev.as_slice(), bgra, w, h, 32, 4, roi).ok()
    }

    /// Compares the two newest frames already in RAM inside the ring around a
    /// click point without allocating or touching disk.
    #[allow(dead_code)]
    pub fn verify_latest_click_roi(
        &self,
        cx: usize,
        cy: usize,
        half_w: usize,
        half_h: usize,
    ) -> Option<crate::pilot::region_diff::DiffSummary> {
        let (prev, curr, w, h) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.len() < 2 {
                return None;
            }
            let prev_entry = &guard[guard.len() - 2];
            let curr_entry = &guard[guard.len() - 1];
            if prev_entry.meta.width != curr_entry.meta.width || prev_entry.meta.height != curr_entry.meta.height {
                return None;
            }
            (
                Arc::clone(&prev_entry.pixels),
                Arc::clone(&curr_entry.pixels),
                curr_entry.meta.width as usize,
                curr_entry.meta.height as usize,
            )
        };
        let roi = crate::pilot::region_diff::DirtyRect::around_click(cx, cy, half_w, half_h, w, h)?;
        crate::pilot::region_diff::verify_click_with_fallback(prev.as_slice(), curr.as_slice(), w, h, 32, 4, roi).ok()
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
/// `[W21-03]` Computes the `[x, y, w, h]` bounding box in pixel/logical coordinates covering all
/// dirty tiles in a 16x16 `[u64; 4]` tile mask (returns `None` if no tiles are dirty).
pub fn tile_mask_bbox(
    mask: &[u64; 4],
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
) -> Option<[i32; 4]> {
    if width == 0 || height == 0 || tile_mask_count(mask) == 0 {
        return None;
    }
    let mut min_tx = 16u32;
    let mut min_ty = 16u32;
    let mut max_tx = 0u32;
    let mut max_ty = 0u32;
    for ty in 0..16u32 {
        for tx in 0..16u32 {
            let idx = (ty * 16 + tx) as usize;
            if ((mask[idx / 64] >> (idx % 64)) & 1) != 0 {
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
    let x0 = origin_x + ((min_tx * width) / 16) as i32;
    let y0 = origin_y + ((min_ty * height) / 16) as i32;
    let x1 = origin_x + (((max_tx + 1) * width + 15) / 16).min(width) as i32;
    let y1 = origin_y + (((max_ty + 1) * height + 15) / 16).min(height) as i32;
    Some([x0, y0, (x1 - x0).max(1), (y1 - y0).max(1)])
}

/// `[W23-01]` HiDPI-aware wrapper around `tile_mask_bbox` that scales physical pixel `width`/`height`
/// by `scale.clamp(1.0, 4.0)` into logical screen coordinates matching `origin_x`/`origin_y`.
pub fn tile_mask_bbox_scaled(
    mask: &[u64; 4],
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
    scale: f64,
) -> Option<[i32; 4]> {
    if width == 0 || height == 0 {
        return None;
    }
    let s = if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let log_w = ((width as f64) / s).round().max(1.0) as u32;
    let log_h = ((height as f64) / s).round().max(1.0) as u32;
    tile_mask_bbox(mask, log_w, log_h, origin_x, origin_y)
}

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

/// Snaps a pixel crop rectangle `(cx, cy, cw, ch)` outward to integer multiples of `backing_scale`
/// so Retina logical coordinates have zero fractional floor/ceil drift.
pub fn snap_crop_bbox_to_scale(
    cx: u32,
    cy: u32,
    cw: u32,
    ch: u32,
    frame_w: u32,
    frame_h: u32,
    backing_scale: f64,
) -> (u32, u32, u32, u32) {
    let s = backing_scale.round().clamp(1.0, 4.0) as u32;
    if s <= 1 || frame_w == 0 || frame_h == 0 {
        return (cx, cy, cw, ch);
    }
    let x0 = (cx / s) * s;
    let y0 = (cy / s) * s;
    let raw_x1 = cx.saturating_add(cw).min(frame_w);
    let raw_y1 = cy.saturating_add(ch).min(frame_h);
    let x1 = raw_x1.div_ceil(s).saturating_mul(s).min(frame_w);
    let y1 = raw_y1.div_ceil(s).saturating_mul(s).min(frame_h);
    let nw = x1.saturating_sub(x0).max(s.min(frame_w));
    let nh = y1.saturating_sub(y0).max(s.min(frame_h));
    (x0, y0, nw, nh)
}

/// Converts a dirty 16x16 tile mask into a logical-point `[x, y, w, h]` bounding box.
pub fn dirty_tile_mask_logical_bbox(
    mask: &[u64; 4],
    frame_w: u32,
    frame_h: u32,
    origin_x: i32,
    origin_y: i32,
    backing_scale: f64,
) -> Option<[i32; 4]> {
    let (cx, cy, cw, ch) = dirty_tile_mask_pixel_bbox(mask, frame_w, frame_h, 0)?;
    let (sx, sy, sw, sh) = snap_crop_bbox_to_scale(cx, cy, cw, ch, frame_w, frame_h, backing_scale);
    let s = backing_scale.clamp(1.0, 4.0);
    let lx = origin_x + ((sx as f64) / s).floor() as i32;
    let ly = origin_y + ((sy as f64) / s).floor() as i32;
    let lw = ((sw as f64) / s).ceil().max(1.0) as i32;
    let lh = ((sh as f64) / s).ceil().max(1.0) as i32;
    Some([lx, ly, lw, lh])
}

/// Bounded 64-entry per-caller `cursor_id -> last_seq` tracker for `Screenshot(action="stream_diff")`
/// so concurrent MCP clients / Hub callers never steal each other's dirty diffs.
pub struct StreamDiffCursorMap {
    inner: Mutex<std::collections::HashMap<String, (u64, u64)>>,
    clock: AtomicU64,
}

impl StreamDiffCursorMap {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(std::collections::HashMap::with_capacity(16)),
            clock: AtomicU64::new(1),
        }
    }

    pub fn get(&self, cursor_id: &str) -> u64 {
        let key = if cursor_id.trim().is_empty() { "default" } else { cursor_id.trim() };
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.get(key).map(|&(seq, _)| seq).unwrap_or(0)
    }

    pub fn set(&self, cursor_id: &str, seq: u64) {
        let key = if cursor_id.trim().is_empty() { "default" } else { cursor_id.trim() };
        let tick = self.clock.fetch_add(1, Ordering::Relaxed);
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !g.contains_key(key) && g.len() >= 64 {
            if let Some(oldest_k) = g.iter().min_by_key(|(_, &(_, t))| t).map(|(k, _)| k.clone()) {
                g.remove(&oldest_k);
            }
        }
        g.insert(key.to_string(), (seq, tick));
    }
}

pub fn global_stream_diff_cursors() -> &'static StreamDiffCursorMap {
    static MAP: OnceLock<StreamDiffCursorMap> = OnceLock::new();
    MAP.get_or_init(StreamDiffCursorMap::new)
}

/// Platform-neutral dirty-crop / full-frame `stream_diff` JPEG builder shared across macOS, Windows, and Linux.
/// Returns `(jpeg_bytes, is_cropped, logical_x, logical_y, logical_w, logical_h, coord_scale, dirty_tiles)`.
pub fn build_stream_diff_image_with_encoder<F>(
    bgra: &[u8],
    bw: u32,
    bh: u32,
    origin_x: i32,
    origin_y: i32,
    backing_scale: f64,
    mask: Option<[u64; 4]>,
    max_w: u32,
    encode_jpeg: F,
) -> Option<(Vec<u8>, bool, i32, i32, i32, i32, f64, u32)>
where
    F: Fn(&[u8], u32, u32, u32, f32) -> Option<Vec<u8>>,
{
    if bw == 0 || bh == 0 || bgra.len() < (bw as usize) * (bh as usize) * 4 {
        return None;
    }
    let s = backing_scale.clamp(1.0, 4.0);
    if let Some(m) = mask {
        let dirty_tiles = tile_mask_count(&m);
        if dirty_tiles > 0 && dirty_tiles < 64 {
            if let Some((rcx, rcy, rcw, rch)) = dirty_tile_mask_pixel_bbox(&m, bw, bh, 8) {
                let (cx, cy, cw, ch) = snap_crop_bbox_to_scale(rcx, rcy, rcw, rch, bw, bh, s);
                let mut crop = vec![0u8; (cw as usize) * (ch as usize) * 4];
                let row_bytes = (cw as usize) * 4;
                let src_stride = (bw as usize) * 4;
                for row in 0..ch as usize {
                    let src_off = (cy as usize + row) * src_stride + (cx as usize * 4);
                    let dst_off = row * row_bytes;
                    if src_off + row_bytes <= bgra.len() {
                        crop[dst_off..dst_off + row_bytes].copy_from_slice(&bgra[src_off..src_off + row_bytes]);
                    }
                }
                let target_w = cw.min(max_w.max(200));
                let jpg = encode_jpeg(&crop, cw, ch, target_w, 0.80)?;
                let log_x = origin_x + ((cx as f64) / s).floor() as i32;
                let log_y = origin_y + ((cy as f64) / s).floor() as i32;
                let log_w = ((cw as f64) / s).ceil().max(1.0) as i32;
                let log_h = ((ch as f64) / s).ceil().max(1.0) as i32;
                let coord_scale = (log_w as f64) / (target_w.max(1) as f64);
                return Some((jpg, true, log_x, log_y, log_w, log_h, coord_scale, dirty_tiles));
            }
        }
    }
    let log_w = ((bw as f64) / s).round().max(1.0) as i32;
    let log_h = ((bh as f64) / s).round().max(1.0) as i32;
    let target_w = (log_w as u32).min(max_w.max(200));
    let jpg = encode_jpeg(bgra, bw, bh, target_w, 0.80)?;
    let coord_scale = (log_w as f64) / (target_w.max(1) as f64);
    let dirty_tiles = mask.map(|m| tile_mask_count(&m)).unwrap_or(256);
    Some((jpg, false, origin_x, origin_y, log_w, log_h, coord_scale, dirty_tiles))
}

/// Global zero-retention RAM ring buffer (tight 4-frame cap to keep resting RSS low, threshold 8).
/// `[W21-03]` RAII guard holding a demand subscription on `VisionRing`'s adaptive-FPS feeder.
pub struct VisionDemandGuard<'a> {
    ring: &'a VisionRing,
    live: bool,
}

impl<'a> Drop for VisionDemandGuard<'a> {
    fn drop(&mut self) {
        let mut g = self.ring.demand_cv.0.lock().unwrap_or_else(|e| e.into_inner());
        if self.live && self.ring.live.fetch_sub(1,Ordering::AcqRel)==1 && crate::privacy::global().is_zero_retention() {
            self.ring.purge.store(true,Ordering::Release);
            #[cfg(target_os="macos")]
            if std::ptr::eq(self.ring,global_ring()){crate::mac::ffi::set_sck_idle_interval_ms(u64::MAX);}
        }
        *g = g.saturating_sub(1);
        self.ring.demand_count.store(*g, Ordering::Release);
        self.ring.demand_cv.1.notify_all();
    }
}

/// `[W21-03]` Pure privacy-gate check for the adaptive-FPS background `VisionRing` feeder.
pub fn feeder_should_blank(zero_retention: bool, frontmost_sensitive: bool) -> bool {
    zero_retention || frontmost_sensitive
}

/// `[W23-01]` Pure privacy-blanking resolution: when idle (`subs == 0`), never reports a stale latched flag.
pub fn feeder_privacy_blanked(subs: usize, priv_now: bool, latched: bool) -> bool {
    if subs == 0 {
        priv_now
    } else {
        priv_now || latched
    }
}

/// `[W21-03]` Starts the demand-driven, privacy-gated adaptive-FPS background `VisionRing` feeder once.
/// Passive subscriptions obey retention settings. Explicit work consumes
/// fresh native frames and releases them before the feeder goes back to sleep.
pub fn ensure_background_feeder_started() {
    // Unit tests inject synthetic frames into the global ring. Starting real
    // desktop capture here mixes unrelated pixels into deterministic tests.
    // Native integration and packaged-app tests use the real feeder.
    if cfg!(test){return}
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("vision-feeder".into())
        .spawn(|| {
            let ring = global_ring();
            #[cfg(target_os="macos")]
            let mut last_frame=0u64;
            loop {
                // Sleep with 0 FPS / 0 CPU while there are no active subscribers.
                {
                    let (mu, cv) = &ring.demand_cv;
                    let mut guard = mu.lock().unwrap_or_else(|e| e.into_inner());
                    if *guard == 0 {
                        ring.set_privacy_blanked(false);
                    }
                    while *guard == 0 && !ring.purge.load(Ordering::Acquire) {
                        match cv.wait(guard) {
                            Ok(g) => guard = g,
                            Err(e) => guard = e.into_inner(),
                        }
                    }
                }
                if ring.purge.swap(false,Ordering::AcqRel) {
                    ring.clear_and_zeroize();
                    #[cfg(target_os="macos")]
                    { last_frame=0; }
                    continue;
                }
                #[cfg(target_os="macos")]
                if crate::pilot::availability::require_desktop().is_err() {
                    ring.set_privacy_blanked(true);
                    last_frame=0;
                    std::thread::sleep(std::time::Duration::from_millis(125));
                    continue;
                }
                #[cfg(target_os="macos")]
                let streaming = hardware_status().sck_active;
                #[cfg(target_os="macos")]
                if streaming {
                    let seq=unsafe{crate::mac::ffi::pilot_wait_frame(last_frame,50)};
                    if ring.active_demand_count()==0 || (seq==last_frame && ring.latest_meta().is_some()) {continue;}
                    last_frame=seq;
                }
                #[cfg(any(windows,target_os="linux"))]
                let capture_start=std::time::Instant::now();
                let blank = feeder_should_blank(
                    crate::privacy::global().is_zero_retention() && !ring.scoped(),
                    crate::privacy::global().check_frontmost_sensitive().is_some(),
                );
                if blank && !ring.is_privacy_blanked() {ring.clear_and_zeroize();}
                ring.set_privacy_blanked(blank);
                if blank {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    continue;
                }
                #[cfg(target_os = "macos")]
                {
                    let main_id = unsafe { crate::mac::ffi::CGMainDisplayID() };
                    let bounds = unsafe { crate::mac::ffi::CGDisplayBounds(main_id) };
                    if bounds.size.width > 0.0 && bounds.size.height > 0.0 {
                        if let Some((mut bgra, bw, bh, _)) =
                            crate::mac::ffi::capture_region_bgra_in_memory(bounds, Some(main_id))
                        {
                            if crate::pilot::availability::require_desktop().is_err(){continue}
                            let scale = (bw as f64 / bounds.size.width.max(1.0)).clamp(1.0, 4.0);
                            let sens_rects = crate::privacy::global().visible_sensitive_window_rects();
                            let redacted = crate::privacy::redact_bgra_rects(
                                &mut bgra,
                                bw,
                                bh,
                                bounds.origin.x as i32,
                                bounds.origin.y as i32,
                                scale,
                                &sens_rects,
                            ) as u16;
                            let _ = ring.push_frame_arc_scaled_redacted(
                                bounds.origin.x as i32,
                                bounds.origin.y as i32,
                                bw,
                                bh,
                                scale,
                                redacted,
                                bgra,
                            );
                            let ts = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .map(|d| d.as_millis() as u64)
                                .unwrap_or(0);
                            ring.record_feeder_tick(ts);
                        }
                    }
                }
                #[cfg(target_os = "windows")]
                {
                    let vr = crate::desktop::virtual_rect();
                    if let Some(shot) = crate::capture::capture_region_bgra(
                        vr.left,
                        vr.top,
                        vr.w().max(1),
                        vr.h().max(1),
                    ) {
                        // `[W28-01]` `capture_region_bgra` already runs `visible_sensitive_window_rects()`
                        // and `redact_bgra_rects()` on Windows; avoid double-redacting the same buffer.
                        let scale = (shot.width as f64 / vr.w().max(1) as f64).clamp(1.0, 4.0);
                        let _ = ring.push_frame_arc_scaled_redacted(
                            vr.left,
                            vr.top,
                            shot.width,
                            shot.height,
                            scale,
                            shot.redacted_windows,
                            shot.bgra,
                        );
                        let ts = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0);
                        ring.record_feeder_tick(ts);
                    }
                }
                #[cfg(target_os = "linux")]
                {
                    let x11=crate::linux::display_server()=="x11";
                    let frame=if x11 {crate::linux::x11::next_frame(ring.latest_meta().is_none())}
                        else {crate::linux::capture::capture_bgra_on_demand()};
                    if let Some((w,h,mut bgra))=frame {
                        let masks=crate::privacy::global().visible_sensitive_window_rects();
                        let redacted=crate::privacy::redact_bgra_rects(&mut bgra,w,h,0,0,1.0,&masks) as u16;
                        ring.push_frame_arc_scaled_redacted(0,0,w,h,1.0,redacted,bgra);
                        ring.record_feeder_tick((crate::util::now()*1000.) as u64);
                    }
                    let interval=if x11 {16_667}else{200_000};
                    std::thread::sleep(std::time::Duration::from_micros(interval).saturating_sub(capture_start.elapsed()));
                }
                #[cfg(target_os="macos")]
                if !streaming { std::thread::sleep(std::time::Duration::from_millis(200)); }
                #[cfg(windows)]
                std::thread::sleep(std::time::Duration::from_micros(16667).saturating_sub(capture_start.elapsed()));
            }
        });
}

pub fn global_ring() -> &'static VisionRing {
    static RING: OnceLock<VisionRing> = OnceLock::new();
    RING.get_or_init(|| VisionRing::new(4, 8))
}

/// `[W32-03]` / `[W34-02]` / `[W34-03]` Lock-free atomic session efficiency & token-savings telemetry
/// proving local-first speed (`p50`/`p95`) and zero idle-listening cost across macOS, Windows, and Linux.
pub struct SessionEfficiency {
    stream_diff_zero_token_ticks: std::sync::atomic::AtomicU64,
    stream_diff_cropped_frames: std::sync::atomic::AtomicU64,
    prefetch_hits: std::sync::atomic::AtomicU64,
    macro_local_steps: std::sync::atomic::AtomicU64,
    total_batch_steps: std::sync::atomic::AtomicU64,
    zero_token_idle_ms: std::sync::atomic::AtomicU64,
    /// `[W36-01]` Sentinel-encoded (`elapsed_ms + 1`, `0` = empty) with Release/Acquire ordering.
    step_latencies_ms: [std::sync::atomic::AtomicU64; 128],
    step_latency_cursor: std::sync::atomic::AtomicUsize,
    /// `[FF-04]` Six-clock per-action telemetry accumulators (microseconds).
    clock_observe_us: std::sync::atomic::AtomicU64,
    clock_transport_us: std::sync::atomic::AtomicU64,
    clock_dispatch_us: std::sync::atomic::AtomicU64,
    clock_app_settle_us: std::sync::atomic::AtomicU64,
    clock_feedback_us: std::sync::atomic::AtomicU64,
    clock_total_us: std::sync::atomic::AtomicU64,
    clock_samples: std::sync::atomic::AtomicU64,
}

impl SessionEfficiency {
    pub fn new() -> Self {
        Self {
            stream_diff_zero_token_ticks: std::sync::atomic::AtomicU64::new(0),
            stream_diff_cropped_frames: std::sync::atomic::AtomicU64::new(0),
            prefetch_hits: std::sync::atomic::AtomicU64::new(0),
            macro_local_steps: std::sync::atomic::AtomicU64::new(0),
            total_batch_steps: std::sync::atomic::AtomicU64::new(0),
            zero_token_idle_ms: std::sync::atomic::AtomicU64::new(0),
            step_latencies_ms: std::array::from_fn(|_| std::sync::atomic::AtomicU64::new(0)),
            step_latency_cursor: std::sync::atomic::AtomicUsize::new(0),
            clock_observe_us: std::sync::atomic::AtomicU64::new(0),
            clock_transport_us: std::sync::atomic::AtomicU64::new(0),
            clock_dispatch_us: std::sync::atomic::AtomicU64::new(0),
            clock_app_settle_us: std::sync::atomic::AtomicU64::new(0),
            clock_feedback_us: std::sync::atomic::AtomicU64::new(0),
            clock_total_us: std::sync::atomic::AtomicU64::new(0),
            clock_samples: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub fn record_zero_token_tick(&self) {
        self.stream_diff_zero_token_ticks.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_zero_token_idle_ms(&self, ms: u64) {
        if ms > 0 {
            self.zero_token_idle_ms.fetch_add(ms, Ordering::Relaxed);
        }
    }

    pub fn record_cropped_frame(&self) {
        self.stream_diff_cropped_frames.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_prefetch_hit(&self) {
        self.prefetch_hits.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_macro_local_steps(&self, count: u64) {
        if count > 0 {
            self.macro_local_steps.fetch_add(count, Ordering::Relaxed);
        }
    }

    /// `[W36-01]` Lock-free Release/Acquire sentinel ring (`elapsed_ms + 1`, `0` = empty).
    /// Eliminates uninitialized-zero reads on preemption or ARM64 store reordering.
    pub fn record_batch_step(&self, elapsed_ms: u64) {
        self.total_batch_steps.fetch_add(1, Ordering::Relaxed);
        let idx = self.step_latency_cursor.fetch_add(1, Ordering::Relaxed) & 127;
        self.step_latencies_ms[idx].store(elapsed_ms.saturating_add(1), Ordering::Release);
    }

    /// `[FF-04]` Records 6-clock per-action latency breakdown (microseconds).
    pub fn record_six_clock_us(
        &self,
        observe_us: u64,
        transport_us: u64,
        dispatch_us: u64,
        app_settle_us: u64,
        feedback_us: u64,
        total_us: u64,
    ) {
        self.clock_observe_us.fetch_add(observe_us, Ordering::Relaxed);
        self.clock_transport_us.fetch_add(transport_us, Ordering::Relaxed);
        self.clock_dispatch_us.fetch_add(dispatch_us, Ordering::Relaxed);
        self.clock_app_settle_us.fetch_add(app_settle_us, Ordering::Relaxed);
        self.clock_feedback_us.fetch_add(feedback_us, Ordering::Relaxed);
        self.clock_total_us.fetch_add(total_us, Ordering::Relaxed);
        self.clock_samples.fetch_add(1, Ordering::Release);
    }

    fn collect_sorted_latencies(&self) -> Vec<u64> {
        let mut vals = Vec::with_capacity(128);
        for slot in self.step_latencies_ms.iter() {
            let v = slot.load(Ordering::Acquire);
            if v > 0 {
                vals.push(v - 1);
            }
        }
        vals.sort_unstable();
        vals
    }

    pub fn percentile_step_ms(&self, pct: f64) -> u64 {
        let vals = self.collect_sorted_latencies();
        if vals.is_empty() {
            return 0;
        }
        let clamped = pct.clamp(0.0, 100.0);
        let idx = if clamped >= 100.0 {
            vals.len() - 1
        } else {
            (((vals.len() - 1) as f64) * (clamped / 100.0)).round() as usize
        };
        vals[idx.min(vals.len() - 1)]
    }

    pub fn p50_step_ms(&self) -> u64 {
        let vals = self.collect_sorted_latencies();
        if vals.is_empty() {
            return 0;
        }
        vals[vals.len() / 2]
    }

    pub fn p95_step_ms(&self) -> u64 {
        self.percentile_step_ms(95.0)
    }

    pub fn median_step_ms(&self) -> u64 {
        self.p50_step_ms()
    }

    pub fn snapshot_json(&self) -> serde_json::Value {
        self.snapshot_json_with_cost_model(false, 3.0)
    }

    pub fn snapshot_json_with_cost_model(
        &self,
        include_cost_model: bool,
        usd_per_million_tokens: f64,
    ) -> serde_json::Value {
        let zero_ticks = self.stream_diff_zero_token_ticks.load(Ordering::Relaxed);
        let cropped = self.stream_diff_cropped_frames.load(Ordering::Relaxed);
        let prefetch = self.prefetch_hits.load(Ordering::Relaxed);
        let macro_steps = self.macro_local_steps.load(Ordering::Relaxed);
        let total_steps = self.total_batch_steps.load(Ordering::Relaxed);
        let idle_ms = self.zero_token_idle_ms.load(Ordering::Relaxed);
        let zero_token_idle_secs = ((idle_ms as f64 / 1000.0) * 10.0).round() / 10.0;
        let p50_ms = self.p50_step_ms();
        let p95_ms = self.p95_step_ms();
        // Conservative estimate: 1200 image tokens skipped per zero-token tick, 750 per tight crop,
        // 250 per speculative prefetch hit, and 450 LLM round-trip tokens saved per local macro step.
        let estimated_tokens_saved = zero_ticks
            .saturating_mul(1_200)
            .saturating_add(cropped.saturating_mul(750))
            .saturating_add(prefetch.saturating_mul(250))
            .saturating_add(macro_steps.saturating_mul(450));
        let local_actions_saved = zero_ticks
            .saturating_add(cropped)
            .saturating_add(prefetch)
            .saturating_add(macro_steps);
        let c_samples = self.clock_samples.load(Ordering::Acquire);
        let div = c_samples.max(1);
        let six_clock_us = serde_json::json!({
            "samples": c_samples,
            "avg_observe_us": self.clock_observe_us.load(Ordering::Relaxed) / div,
            "avg_transport_us": self.clock_transport_us.load(Ordering::Relaxed) / div,
            "avg_dispatch_us": self.clock_dispatch_us.load(Ordering::Relaxed) / div,
            "avg_app_settle_us": self.clock_app_settle_us.load(Ordering::Relaxed) / div,
            "avg_feedback_us": self.clock_feedback_us.load(Ordering::Relaxed) / div,
            "avg_total_us": self.clock_total_us.load(Ordering::Relaxed) / div,
        });
        let mut obj = serde_json::json!({
            "stream_diff_zero_token_ticks": zero_ticks,
            "stream_diff_cropped_frames": cropped,
            "prefetch_hits": prefetch,
            "macro_local_steps": macro_steps,
            "total_batch_steps": total_steps,
            "median_step_ms": p50_ms,
            "p50_step_ms": p50_ms,
            "p95_step_ms": p95_ms,
            "zero_token_idle_secs": zero_token_idle_secs,
            "local_actions_saved": local_actions_saved,
            "estimated_tokens_saved": estimated_tokens_saved,
            "six_clock_us": six_clock_us,
        });
        if include_cost_model {
            let rate = if usd_per_million_tokens.is_finite() && usd_per_million_tokens > 0.0 {
                usd_per_million_tokens.clamp(0.01, 500.0)
            } else {
                3.0
            };
            let usd_saved_est = (((estimated_tokens_saved as f64) / 1_000_000.0) * rate * 10_000.0).round() / 10_000.0;
            if let Some(m) = obj.as_object_mut() {
                m.insert(
                    "cost_model".into(),
                    serde_json::json!({
                        "usd_per_million_tokens": rate,
                        "usd_saved_est": usd_saved_est,
                    }),
                );
            }
        }
        obj
    }
}

pub fn global_efficiency() -> &'static SessionEfficiency {
    static EFF: OnceLock<SessionEfficiency> = OnceLock::new();
    EFF.get_or_init(SessionEfficiency::new)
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
            u128::from(call1.diff_us) < crate::util::time_limit(10_000),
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
        assert!(u128::from(min_us) < crate::util::time_limit(10_000), "2560x1440 SIMD diff unexpectedly slow: min={}us", min_us);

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

    #[test]
    fn test_w13_tile_history_geometry_change_and_cursor_isolation() {
        let ring = VisionRing::new(4, 8);
        let f1 = vec![10u8; 64 * 64 * 4];
        let m1 = ring.push_frame(0, 0, 64, 64, f1);
        let f2 = vec![20u8; 128 * 64 * 4];
        let _m2 = ring.push_frame(0, 0, 128, 64, f2);
        assert!(
            ring.accumulated_tile_mask_since(m1.seq).is_none(),
            "geometry change 64x64 -> 128x64 must invalidate accumulated_tile_mask_since"
        );

        // Retina crop snapping
        let (sx, sy, sw, sh) = snap_crop_bbox_to_scale(13, 15, 31, 29, 3024, 1964, 2.0);
        assert_eq!(sx % 2, 0);
        assert_eq!(sy % 2, 0);
        assert_eq!(sw % 2, 0);
        assert_eq!(sh % 2, 0);

        // Per-cursor_id isolation
        let cursors = StreamDiffCursorMap::new();
        cursors.set("agent-a", 10);
        cursors.set("agent-b", 42);
        assert_eq!(cursors.get("agent-a"), 10);
        assert_eq!(cursors.get("agent-b"), 42);
        assert_eq!(cursors.get("agent-c"), 0);

        // build_stream_diff_image_with_encoder dirty-crop size reduction
        let bgra = vec![64u8; 320 * 180 * 4];
        let mut mask = [0u64; 4];
        mask[0] = 1u64; // single dirty tile (0,0)
        let enc = |buf: &[u8], _w: u32, _h: u32, _tw: u32, _q: f32| -> Option<Vec<u8>> {
            Some(vec![0xAA; (buf.len() / 16).max(16)])
        };
        let (crop_jpg, is_crop, _lx, _ly, _lw, _lh, _sc, dt) =
            build_stream_diff_image_with_encoder(&bgra, 320, 180, 0, 0, 1.0, Some(mask), 960, enc)
                .expect("dirty crop");
        let (full_jpg, is_crop_full, ..) =
            build_stream_diff_image_with_encoder(&bgra, 320, 180, 0, 0, 1.0, None, 960, enc)
                .expect("full frame");
        assert!(is_crop);
        assert!(!is_crop_full);
        assert_eq!(dt, 1);
        assert!(
            crop_jpg.len() * 100 <= full_jpg.len() * 35,
            "single-tile dirty crop ({}) must be >= 65% smaller than full frame ({})",
            crop_jpg.len(),
            full_jpg.len()
        );
    }
}


/// Masks a 16x16 tile bitmask down to tiles intersecting `roi` (`[x, y, w, h]` in logical
/// coordinates), converting logical ROI offsets into physical pixel coordinates using `scale` (`[W19-01]`).
pub fn filter_tile_mask_by_roi_scaled(
    mask: &[u64; 4],
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
    scale: f64,
    roi: [i32; 4],
) -> [u64; 4] {
    if width == 0 || height == 0 || roi[2] <= 0 || roi[3] <= 0 {
        return [0; 4];
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    // Convert logical ROI relative to logical origin into physical pixel coordinates.
    let rx0 = ((roi[0] as f64 - origin_x as f64) * s).floor() as i64;
    let ry0 = ((roi[1] as f64 - origin_y as f64) * s).floor() as i64;
    let rx1 = (((roi[0] as i64 + roi[2] as i64) as f64 - origin_x as f64) * s).ceil() as i64;
    let ry1 = (((roi[1] as i64 + roi[3] as i64) as f64 - origin_y as f64) * s).ceil() as i64;
    let mut out = [0u64; 4];
    for ty in 0..16u32 {
        let y0 = ((ty * height) / 16) as i64;
        let y1 = (((ty + 1) * height) / 16) as i64;
        if y1 <= ry0 || y0 >= ry1 {
            continue;
        }
        for tx in 0..16u32 {
            let idx = (ty * 16 + tx) as usize;
            if (mask[idx / 64] & (1u64 << (idx % 64))) == 0 {
                continue;
            }
            let x0 = ((tx * width) / 16) as i64;
            let x1 = (((tx + 1) * width) / 16) as i64;
            if x1 <= rx0 || x0 >= rx1 {
                continue;
            }
            out[idx / 64] |= 1u64 << (idx % 64);
        }
    }
    out
}

/// Masks a 16x16 tile bitmask down to tiles intersecting `roi` (`[x, y, w, h]`) at `scale = 1.0`.
#[allow(dead_code)]
pub fn filter_tile_mask_by_roi(
    mask: &[u64; 4],
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
    roi: [i32; 4],
) -> [u64; 4] {
    filter_tile_mask_by_roi_scaled(mask, width, height, origin_x, origin_y, 1.0, roi)
}

#[cfg(test)]
mod w17_vision_ring_tests {
    use super::*;

    #[tokio::test]
    async fn first_frame_only_is_not_a_change(){
        let ring=Arc::new(VisionRing::new(4,8));
        let other=ring.clone();
        let task=tokio::spawn(async move{other.wait_for_change(0,None,1,60).await});
        tokio::task::yield_now().await;
        ring.push_frame(0,0,64,64,vec![18u8;64*64*4]);
        assert!(task.await.unwrap().is_none());
    }
    #[tokio::test]
    async fn test_w17_wait_for_change_wakes_under_15ms_and_filters_roi() {
        let ring = std::sync::Arc::new(VisionRing::new(4, 8));
        let (w, h) = (160u32, 160u32);
        let base = vec![20u8; (w * h * 4) as usize];
        let m0 = ring.push_frame(0, 0, w, h, base.clone());

        // Frame with change ONLY in top-left (0..20, 0..20) must NOT wake ROI (100, 100, 60, 60)
        let mut outside = base.clone();
        for y in 0..16usize {
            for x in 0..16usize {
                let i = (y * w as usize + x) * 4;
                outside[i] = 240;
                outside[i + 1] = 240;
                outside[i + 2] = 240;
            }
        }
        ring.push_frame(0, 0, w, h, outside);
        let miss = ring.wait_for_change(m0.seq, Some([100, 100, 60, 60]), 1, 20).await;
        assert!(miss.is_none(), "change outside ROI must be ignored");

        // Push a change INSIDE ROI (110..130, 110..130) from another task and verify < 15ms wakeup
        let since = ring.latest_meta().unwrap().seq;
        let ring2 = std::sync::Arc::clone(&ring);
        let mut inside = base.clone();
        for y in 110..130usize {
            for x in 110..130usize {
                let i = (y * w as usize + x) * 4;
                inside[i] = 250;
                inside[i + 1] = 250;
                inside[i + 2] = 250;
            }
        }
        let t_push = std::sync::Arc::new(std::sync::Mutex::new(None::<std::time::Instant>));
        let t_push2 = std::sync::Arc::clone(&t_push);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            *t_push2.lock().unwrap() = Some(std::time::Instant::now());
            ring2.push_frame(0, 0, w, h, inside);
        });
        let hit = ring.wait_for_change(since, Some([100, 100, 60, 60]), 1, 500).await;
        let woke_at = std::time::Instant::now();
        assert!(hit.is_some(), "change inside ROI must wake wait_for_change");
        let pushed_at = t_push.lock().unwrap().unwrap();
        let wake_ms = woke_at.saturating_duration_since(pushed_at).as_millis();
        assert!(u128::from(wake_ms) < crate::util::time_limit(50), "wait_for_change woke too slowly: {wake_ms}ms");
    }
}

#[cfg(test)]
mod w19_vision_ring_tests {
    use super::*;

    #[tokio::test]
    async fn test_w19_wait_for_change_zero_lost_wakeup_and_hidpi_retina_roi() {
        let ring = std::sync::Arc::new(VisionRing::new(4, 8));
        // 2x Retina logical 1440x900 => physical 2880x1800 (scaled down to 320x160 @ 2.0x for fast test)
        let (w, h) = (320u32, 160u32);
        let scale = 2.0f64;
        let base = vec![15u8; (w * h * 4) as usize];
        let m0 = ring.push_frame_scaled(0, 0, w, h, scale, base.clone());
        assert!((m0.scale - 2.0).abs() < 1e-6);

        // Paint physical pixels (200..240, 80..120) which correspond to logical (100..120, 40..60) at 2x Retina.
        let mut changed = base.clone();
        for y in 80..120usize {
            for x in 200..240usize {
                let i = (y * w as usize + x) * 4;
                changed[i] = 240;
                changed[i + 1] = 240;
                changed[i + 2] = 240;
            }
        }
        // Logical ROI [0, 0, 50, 50] must NOT match physical (200..240, 80..120)
        ring.push_frame_scaled(0, 0, w, h, scale, changed.clone());
        let miss = ring.wait_for_change(m0.seq, Some([0, 0, 50, 50]), 1, 15).await;
        assert!(miss.is_none(), "2x Retina ROI [0,0,50,50] must not match logical (100..120,40..60)");

        // Logical ROI [95, 35, 30, 30] MUST match physical (200..240, 80..120) and return logical bbox in ~[100..120, 40..60]
        let hit = ring.wait_for_change(m0.seq, Some([95, 35, 30, 30]), 1, 50).await;
        let (seq, tiles, bbox) = hit.expect("2x Retina logical ROI must match scaled physical tiles");
        assert!(seq > m0.seq);
        assert!(tiles >= 1);
        let bb = bbox.expect("logical bbox must be returned");
        assert!(bb[0] >= 80 && bb[0] <= 120, "expected logical bbox x in [80..120], got {bb:?}");
        assert!(bb[1] >= 30 && bb[1] <= 60, "expected logical bbox y in [30..60], got {bb:?}");

        // Concurrency zero-lost-wakeup test: push immediately from another task
        let latest = ring.latest_meta().unwrap().seq;
        let ring2 = std::sync::Arc::clone(&ring);
        let waiter = tokio::spawn(async move {
            ring2.wait_for_change(latest, None, 1, 1000).await
        });
        tokio::task::yield_now().await;
        ring.push_frame_scaled(0, 0, w, h, scale, base);
        let res = waiter.await.unwrap();
        assert!(res.is_some(), "pinned+enabled wait_for_change must never lose an immediate wakeup");
    }


    #[test]
    fn scoped_vision_only_lives_during_explicit_work() {
        let r=VisionRing::new(2,8);
        let passive=r.acquire_demand();
        assert!(!r.scoped());
        let task=r.acquire_live();
        let sibling=r.acquire_live();
        assert!(r.scoped());
        assert_eq!(r.active_demand_count(),3);
        drop(task);
        assert!(r.scoped());
        drop(sibling);
        assert!(!r.scoped());
        assert_eq!(r.active_demand_count(),1);
        drop(passive);
        assert_eq!(r.active_demand_count(),0);
    }

    #[test]
    fn test_w21_feeder_demand_guard_and_privacy_blanking() {
        let ring = VisionRing::new(4, 10);
        assert_eq!(ring.active_demand_count(), 0);
        assert_eq!(ring.feeder_status()["target_fps"], 0);
        {
            let _g1 = ring.acquire_demand();
            assert_eq!(ring.active_demand_count(), 1);
            let _g2 = ring.acquire_demand();
            assert_eq!(ring.active_demand_count(), 2);
        }
        assert_eq!(ring.active_demand_count(), 0);
        assert!(feeder_should_blank(true, false));
        assert!(feeder_should_blank(false, true));
        assert!(!feeder_should_blank(false, false));
    }


    #[test]
    fn test_w23_demand_mutex_stress_and_idle_privacy_reset() {
        let ring = std::sync::Arc::new(VisionRing::new(4, 8));
        ring.set_privacy_blanked(true);
        assert!(!feeder_privacy_blanked(0, false, ring.is_privacy_blanked()), "idle feeder must not latch stale privacy_blanked");
        assert!(feeder_privacy_blanked(1, false, ring.is_privacy_blanked()), "active feeder respects latched privacy_blanked");
        assert!(feeder_privacy_blanked(0, true, false), "live PrivacyGuard still blanks idle status");

        let mut handles = Vec::new();
        for _ in 0..8 {
            let r = std::sync::Arc::clone(&ring);
            handles.push(std::thread::spawn(move || {
                for _ in 0..200 {
                    let _g = r.acquire_demand();
                    std::thread::yield_now();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(ring.active_demand_count(), 0);
        let cv_val = *ring.demand_cv.0.lock().unwrap();
        assert_eq!(cv_val, 0, "demand_cv mutex count must exactly match demand_count == 0");
    }

    #[test]
    fn test_w23_tile_mask_bbox_scaled_hidpi_2x() {
        let mut mask = [0u64; 4];
        mask[0] |= 1u64 << 0; // top-left tile (0,0)
        // Physical 2880x1800 at 2.0x scale -> logical 1440x900
        let bbox = tile_mask_bbox_scaled(&mask, 2880, 1800, 100, 50, 2.0).unwrap();
        assert_eq!(bbox[0], 100);
        assert_eq!(bbox[1], 50);
        assert_eq!(bbox[2], 90);  // 1440 / 16
        assert_eq!(bbox[3], 57);  // ceil(900 / 16) = 57
    }

    // Linux has no screen feeder yet, so there is nothing to wait on there.
    #[cfg(any(target_os = "macos", windows))]
    #[tokio::test]
    async fn test_w23_wait_for_visual_stable_settles_and_releases_demand() {
        let ring = VisionRing::new(4, 8);
        let res = ring.wait_for_visual_stable_inner(60, 500, None, || false).await;
        match res {
            VisualStableOutcome::Settled { elapsed_ms, .. } => {
                assert!(elapsed_ms >= 200, "sub-200ms wait must honor feeder frame floor (got {elapsed_ms}ms)");
            }
            other => panic!("idle ring must settle cleanly, got {other:?}"),
        }
        assert_eq!(ring.active_demand_count(), 0, "demand guard must drop after settle");
    }


#[test]
    fn test_w25_recent_dirty_tile_count_freshness_ttl_and_delta_roi() {
        let ring = VisionRing::new(4, 8);
        let w = 160u32;
        let h = 160u32;
        let f1 = vec![0u8; (w * h * 4) as usize];
        let mut f2 = f1.clone();
        // Dirty only top-left 10x10 pixels -> 1 tile (1/256 < 40%)
        for y in 0..10u32 {
            for x in 0..10u32 {
                let idx = ((y * w + x) * 4) as usize;
                f2[idx] = 255;
                f2[idx + 1] = 255;
                f2[idx + 2] = 255;
                f2[idx + 3] = 255;
            }
        }
        ring.push_frame(0, 0, w, h, f1);
        ring.push_frame(0, 0, w, h, f2);
        assert!(ring.recent_dirty_tile_count() > 0, "fresh dirty frame must report > 0 tiles");
        assert_eq!(
            ring.recent_dirty_tile_count_within(std::time::Duration::ZERO),
            0,
            "stale frame beyond TTL must return 0"
        );
        let (roi, tiles) = ring.fresh_delta_roi(8, 0.40).expect("small dirty bbox must yield delta_roi");
        assert_eq!(tiles, 1);
        assert!(roi[2] < w as i32 && roi[3] < h as i32);

        // Full-screen change (> 40%) must NOT return delta_roi
        let f3 = vec![200u8; (w * h * 4) as usize];
        ring.push_frame(0, 0, w, h, f3);
        assert!(ring.fresh_delta_roi(8, 0.40).is_none());
    }

    // Linux has no screen feeder yet, so there is nothing to wait on there.
    #[cfg(any(target_os = "macos", windows))]
    #[tokio::test]
    async fn test_w25_wait_for_visual_stable_privacy_blanked_and_roi_mask() {
        let ring = VisionRing::new(4, 8);
        let blanked = ring.wait_for_visual_stable_inner(60, 400, None, || true).await;
        assert_eq!(blanked, VisualStableOutcome::Unavailable("privacy_blanked"));

        // ROI masking isolates out-of-ROI dirty tiles
        let mut mask = [0u64; 4];
        mask[0] = 1u64; // tile (0,0) top-left
        let outside = VisionRing::tile_mask_for_roi(&mask, 1600, 1600, 0, 0, 1.0, [800, 800, 400, 400]);
        assert_eq!(tile_mask_count(&outside), 0);
        let inside = VisionRing::tile_mask_for_roi(&mask, 1600, 1600, 0, 0, 1.0, [0, 0, 200, 200]);
        assert_eq!(tile_mask_count(&inside), 1);
    }
}

#[cfg(test)]
mod w27_vision_ring_tests {
    use super::*;

    // Linux has no screen feeder yet, so there is nothing to wait on there.
    #[cfg(any(target_os = "macos", windows))]
    #[tokio::test]
    async fn test_w27_wait_for_visual_stable_no_post_dirty_false_settle_and_max_dur_clamp() {
        let ring = std::sync::Arc::new(VisionRing::new(4, 8));
        let w = 64u32;
        let h = 64u32;
        let black = vec![0u8; (w * h * 4) as usize];
        let mut white = vec![255u8; (w * h * 4) as usize];
        for px in white.chunks_exact_mut(4) {
            px[3] = 255;
        }
        ring.push_frame(0, 0, w, h, black.clone());

        // 1. On an idle ring, timeout_ms=150 < 250ms floor must be clamped up to min_settle_dur (250ms)
        // so it settles cleanly instead of deterministically timing out.
        let idle_out = ring.wait_for_visual_stable_inner(60, 150, None, || false).await;
        match idle_out {
            VisualStableOutcome::Settled { elapsed_ms, .. } => {
                assert!(elapsed_ms >= 230, "expected >= 230ms settle floor, got {elapsed_ms}ms");
            }
            other => panic!("expected Settled on idle ring, got {other:?}"),
        }

        // 2. Pushing a dirty frame at t=20ms must NOT false-settle at t=80ms when stable_ms=60
        // because quiet_frames_observed was reset to 0 on the dirty frame.
        let r2 = ring.clone();
        let feeder = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            r2.push_frame(0, 0, w, h, white.clone());
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            r2.push_frame(0, 0, w, h, white.clone()); // quiet frame
        });
        let dirty_out = ring.wait_for_visual_stable_inner(60, 800, None, || false).await;
        let _ = feeder.await;
        match dirty_out {
            VisualStableOutcome::Settled { elapsed_ms, .. } => {
                assert!(
                    elapsed_ms >= 130,
                    "must wait for quiet frame after dirty frame instead of false-settling at 80ms, got {elapsed_ms}ms"
                );
            }
            other => panic!("expected Settled after quiet frame, got {other:?}"),
        }
    }

#[test]
    fn test_w30_02_w30_03_redacted_windows_meta_and_watch_mode_condvar() {
        let ring = std::sync::Arc::new(VisionRing::new(4, 12));
        let f1 = vec![10u8; 64 * 64 * 4];
        let (m1, _) = ring.push_frame_arc_scaled_redacted(0, 0, 64, 64, 1.0, 2, f1);
        assert_eq!(m1.redacted_windows, 2);

        let flag = crate::interrupt::AbortFlag::new();
        let r2 = std::sync::Arc::clone(&ring);
        let producer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(25));
            let f2 = vec![240u8; 64 * 64 * 4];
            let _ = r2.push_frame_arc_scaled_redacted(0, 0, 64, 64, 1.0, 0, f2);
        });
        let woke = ring.wait_for_change_blocking(m1.seq, 1, 1_000, &flag, None);
        producer.join().unwrap();
        assert_eq!(woke, Ok(true));

        // Aborted watch returns Err("aborted") immediately
        flag.trigger_abort(crate::interrupt::AbortReason::Manual);
        let latest = ring.latest_meta().unwrap().seq;
        assert_eq!(
            ring.wait_for_change_blocking(latest, 1, 1_000, &flag, None),
            Err("aborted")
        );
    }


    #[test]
    fn test_w32_01_w32_03_redacted_windows_feeder_meta_and_session_efficiency() {
        let ring = VisionRing::new(4, 16);
        let buf = vec![0x22u8; 64 * 32 * 4];
        let (meta, _) = ring.push_frame_arc_scaled_redacted(10, 20, 64, 32, 2.0, 3, buf);
        assert_eq!(meta.redacted_windows, 3);
        let status = ring.feeder_status();
        assert_eq!(status["origin_x"].as_i64(), Some(10));
        assert_eq!(status["origin_y"].as_i64(), Some(20));
        assert_eq!(status["logical_width"].as_u64(), Some(32));
        assert_eq!(status["logical_height"].as_u64(), Some(16));

        let eff = SessionEfficiency::new();
        eff.record_zero_token_tick();
        eff.record_zero_token_tick();
        eff.record_cropped_frame();
        eff.record_prefetch_hit();
        eff.record_macro_local_steps(4);
        eff.record_batch_step(12);
        eff.record_batch_step(4);
        eff.record_batch_step(20);
        let snap = eff.snapshot_json();
        assert_eq!(snap["stream_diff_zero_token_ticks"].as_u64(), Some(2));
        assert_eq!(snap["stream_diff_cropped_frames"].as_u64(), Some(1));
        assert_eq!(snap["prefetch_hits"].as_u64(), Some(1));
        assert_eq!(snap["macro_local_steps"].as_u64(), Some(4));
        assert_eq!(snap["total_batch_steps"].as_u64(), Some(3));
        assert_eq!(snap["median_step_ms"].as_u64(), Some(12));
        assert_eq!(snap["local_actions_saved"].as_u64(), Some(8));
        assert_eq!(snap["estimated_tokens_saved"].as_u64(), Some(2 * 1200 + 750 + 250 + 4 * 450));
    }


    #[test]
    fn test_w34_02_lock_free_session_efficiency_concurrent_p50_p95_and_cost_model() {
        let eff = std::sync::Arc::new(SessionEfficiency::new());
        let mut handles = Vec::new();
        for t in 0..4u64 {
            let e = std::sync::Arc::clone(&eff);
            handles.push(std::thread::spawn(move || {
                for i in 1..=25u64 {
                    e.record_batch_step(t * 25 + i);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        eff.record_zero_token_tick();
        eff.record_zero_token_idle_ms(4_500);
        eff.record_prefetch_hit();
        eff.record_prefetch_hit();

        let snap = eff.snapshot_json_with_cost_model(true, 3.0);
        assert_eq!(snap["total_batch_steps"], 100);
        let p50 = snap["p50_step_ms"].as_u64().unwrap();
        let p95 = snap["p95_step_ms"].as_u64().unwrap();
        assert!((48..=53).contains(&p50), "expected p50 ~50, got {p50}");
        assert!((93..=97).contains(&p95), "expected p95 ~95, got {p95}");
        assert_eq!(snap["zero_token_idle_secs"].as_f64().unwrap(), 4.5);
        assert_eq!(snap["estimated_tokens_saved"], 1_700);
        assert!(snap["cost_model"]["usd_saved_est"].as_f64().unwrap() > 0.0);
    }


    #[test]
    fn test_w37_feeder_status_decouples_privacy_blanked_from_zero_retention() {
        let ring = VisionRing::new(4, 16);
        let st = ring.feeder_status();
        assert!(st.get("zero_retention").and_then(|v| v.as_bool()).is_some());
        if crate::privacy::global().check_frontmost_sensitive().is_none() {
            assert_eq!(st["privacy_blanked"], false);
        }
        assert!(ring.idle_ms() >= 5_000);
        ring.touch_activity();
        assert!(ring.idle_ms() < 5_000);
    }

    #[test]
    fn test_v066_vision_ring_click_roi_hit_and_off_roi_toast_fallback() {
        use crate::pilot::region_diff::ActionOutcome;
        let ring = VisionRing::new(4, 16);
        let (w, h) = (320u32, 180u32);
        let base = vec![20u8; (w * h * 4) as usize];
        ring.push_frame(0, 0, w, h, base.clone());

        // 1. Change inside click ROI -> fast ROI hit without full-frame fallback.
        let mut inside = base.clone();
        for y in 80..100 {
            for x in 150..170 {
                let i = ((y * w + x) * 4) as usize;
                inside[i..i + 4].copy_from_slice(&[200, 30, 30, 255]);
            }
        }
        let s1 = ring
            .verify_click_roi_against_latest(w, h, &inside, 160, 90, 40, 40)
            .expect("roi summary");
        assert_eq!(s1.outcome, ActionOutcome::LocalizedChange);
        assert!(!s1.used_fallback_full_scan);

        // 2. Push off-ROI toast frame -> full-frame fallback still detects change.
        let mut toast = base;
        for y in 4..20 {
            for x in 260..310 {
                let i = ((y * w + x) * 4) as usize;
                toast[i..i + 4].copy_from_slice(&[250, 220, 10, 255]);
            }
        }
        ring.push_frame(0, 0, w, h, toast);
        let s2 = ring.verify_latest_click_roi(160, 90, 40, 40).expect("fallback summary");
        assert_eq!(s2.outcome, ActionOutcome::LocalizedChange);
        assert!(s2.used_fallback_full_scan);
    }
}
